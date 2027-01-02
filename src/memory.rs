//! Memory estimate for a configuration: how much VRAM and RAM Ares will take
//! for it, what the memory is for, and whether it fits.
//!
//! Two sources, best first. Ares logs its own figures every time it loads a
//! model; [`LoadRecorder`] reads them and [`Profiles`] keeps them per model
//! file. Without them a formula works from the GGUF file: exact tensor sizes,
//! layer and head counts. A measured load calibrates the formula part by
//! part, so changing the context, the parallel requests or the K/V format
//! still moves the estimate. Ares plans for itself at load; this is a
//! forecast, and the result says which source it rests on.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gguf::{GgufLayout, read_layout};
use crate::util::{expand_path, now_secs};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// What Ares leaves unreserved on a device after its plan (start log:
/// "beyond the 256.0 MiB left unreserved").
const UNRESERVED: u64 = 256 * MIB;
/// What the engine's CUDA context holds before a plan, when no load of this
/// machine has been measured yet (measured 238 MiB on an RTX 4080).
const ENGINE_HELD: u64 = 240 * MIB;
/// What Ares leaves available below its RAM limit when it starts (Ares
/// `crates/runtime/src/ram/machine.rs`): the kernel's own reserve (the high
/// watermarks of its zones) plus what other programs could take while it
/// releases (2 GiB/s for 150 ms), at most a sixteenth of the machine. It grows
/// toward that most as Ares sees other programs grow; 501.1 MiB measured on a
/// fresh start here, up to 3.91 GiB later.
fn ram_headroom(host: &Host) -> u64 {
    let start = host.kernel_reserve + (2.0 * GIB as f64 * 0.15) as u64;
    if host.ram_total > 0 {
        start.min(host.ram_total / 16)
    } else {
        start
    }
}
/// Ares decides whether a dense model's context fits by its own plan, which
/// came out about 100 MiB above what the load then took (measured: it held
/// 99,968 tokens where the measured parts leave room for 103,000).
const PLAN_MARGIN: u64 = 112 * MIB;
/// Less than this to spare is shown as tight.
const TIGHT: u64 = 512 * MIB;

// ---------------------------------------------------------------------------
// Facts from the model file

/// What the estimate needs from a GGUF file.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelFacts {
    pub architecture: String,
    pub name: Option<String>,
    pub trained_context: u64,
    pub tensor_bytes: u64,
    pub token_embd_bytes: u64,
    pub vocab: u64,
    /// Tensors of the MTP block(s) at the end of the model.
    pub mtp_bytes: u64,
    /// The routed experts of those MTP blocks (part of `mtp_bytes`): a
    /// mixture's block, such as Qwen4-35B-A3B's layer 40, has experts too.
    pub mtp_expert_bytes: u64,
    /// Routed experts of a mixture of experts, without the MTP block's.
    pub expert_bytes: u64,
    /// Experts per layer, how many a token uses, and the layers that have them.
    pub expert_count: u64,
    pub experts_used: u64,
    pub moe_layers: u64,
    /// The width of the model; a mixture's step buffers grow with it.
    pub embedding_length: u64,
    /// Flash-Next's per-layer n-gram embedding table, which Ares reads from
    /// the SSD row by row instead of loading it.
    pub ngram_table_bytes: u64,
    /// Flash-Next's attention indexer: layers and key length. Its keys of
    /// every page stay in VRAM.
    pub indexer_layers: u64,
    pub indexer_key_length: u64,
    pub attention_layers: u64,
    pub mtp_attention_layers: u64,
    pub kv_heads: u64,
    pub key_length: u64,
    pub value_length: u64,
    pub recurrent_layers: u64,
    pub recurrent_bytes_per_layer: u64,
    /// Muse Glimmer's sliding-window attention layers and their window in
    /// cells. Under K/V formats without a tile mean (f16, q8) they keep a
    /// per-sequence ring of the window instead of full-context pages (Ares
    /// `Shape::ring_layer`).
    pub sliding_layers: u64,
    pub sliding_window: u64,
    /// A DFlash drafter file: what Ares sizes it by.
    pub dflash: Option<DflashShape>,
}

impl ModelFacts {
    pub fn from_layout(layout: &GgufLayout) -> Self {
        let get = |key: &str| layout.arch_u64(key).unwrap_or(0);
        let blocks = get("block_count");
        let main_blocks = blocks.saturating_sub(get("nextn_predict_layers"));
        let mut facts = ModelFacts {
            architecture: layout.architecture().unwrap_or_default().to_owned(),
            name: layout
                .metadata
                .get("general.name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            trained_context: get("context_length"),
            tensor_bytes: layout.tensor_bytes(),
            kv_heads: layout.arch_u64_max("attention.head_count_kv").unwrap_or(0),
            key_length: get("attention.key_length"),
            value_length: get("attention.value_length"),
            expert_count: get("expert_count"),
            experts_used: get("expert_used_count"),
            embedding_length: get("embedding_length"),
            indexer_key_length: get("attention.indexer.key_length"),
            sliding_window: get("attention.sliding_window"),
            dflash: DflashShape::from_layout(layout),
            ..Default::default()
        };
        if facts.key_length == 0 {
            let heads = get("attention.head_count").max(1);
            facts.key_length = get("embedding_length") / heads;
            facts.value_length = facts.key_length;
        }
        if facts.sliding_window > 0 {
            let pattern = layout.architecture().and_then(|arch| {
                layout
                    .int_arrays
                    .get(&format!("{arch}.attention.sliding_window_pattern"))
            });
            facts.sliding_layers =
                pattern.map_or(0, |p| p.iter().filter(|v| **v != 0).count()) as u64;
        }
        // Mistral 5 Nano names its tensors otherwise: a recurrent layer has an
        // `attn_k` too, and an attention layer's index key is `indexer.attn_k`.
        let nano = facts.architecture == crate::companions::NEMOCHONK;
        let (attention, index_key, recurrent) = if nano {
            (
                ".indexer.attn_k.weight",
                ".indexer.attn_k.weight",
                ".ssm_a.weight",
            )
        } else {
            (
                ".attn_k.weight",
                ".indexer.k_proj.weight",
                ".ssm_out.weight",
            )
        };
        let mut conv_channels = 0;
        for tensor in &layout.tensors {
            let name = tensor.name.as_str();
            if name == "token_embd.weight" {
                facts.token_embd_bytes = tensor.bytes;
                facts.vocab = tensor.dims.get(1).copied().unwrap_or(0);
            }
            let block = name
                .strip_prefix("blk.")
                .and_then(|rest| rest.split('.').next())
                .and_then(|n| n.parse::<u64>().ok());
            let is_mtp = block.is_some_and(|block| main_blocks > 0 && block >= main_blocks);
            // `blk.N.ffn_*_exps` in a model, `mtp.layers.N.mlp.experts.*` in a
            // Flash-Next MTP block file. The experts of an MTP block carried
            // as the model's last block are the block's, not the model's.
            if name.contains("_exps") || name.contains(".mlp.experts.") {
                if is_mtp {
                    facts.mtp_expert_bytes += tensor.bytes;
                } else {
                    facts.expert_bytes += tensor.bytes;
                }
            }
            if name.ends_with(".ffn_down_exps.weight") && !is_mtp {
                facts.moe_layers += 1;
            }
            if name == "per_layer_token_embd.weight" {
                facts.ngram_table_bytes = tensor.bytes;
            }
            if name.ends_with(index_key) && !is_mtp {
                facts.indexer_layers += 1;
            }
            if block.is_none() {
                continue;
            }
            if is_mtp {
                facts.mtp_bytes += tensor.bytes;
            }
            if name.ends_with(attention) {
                if is_mtp {
                    facts.mtp_attention_layers += 1;
                } else {
                    facts.attention_layers += 1;
                }
            }
            if !is_mtp && name.ends_with(recurrent) {
                facts.recurrent_layers += 1;
            }
            if name.ends_with(".ssm_conv1d.weight") {
                conv_channels = tensor.dims.get(1).copied().unwrap_or(0);
            }
        }
        // Gated DeltaNet state of one sequence and layer: an f32 matrix per
        // value head, plus the convolution's last (kernel - 1) inputs.
        let v_heads = get("ssm.time_step_rank");
        let state = get("ssm.state_size");
        let inner = get("ssm.inner_size");
        if v_heads > 0 && state > 0 {
            let head_v = inner / v_heads;
            facts.recurrent_bytes_per_layer = v_heads * state * head_v * 4
                + get("ssm.conv_kernel").saturating_sub(1) * conv_channels * 4;
        }
        facts
    }

    pub fn supported(&self) -> bool {
        crate::companions::ares_runs(&self.architecture)
    }

    pub fn is_moe(&self) -> bool {
        self.moe()
    }

    fn moe(&self) -> bool {
        self.expert_bytes > 0
    }

    /// Bytes of one expert of one layer.
    fn expert_size(&self) -> f64 {
        let n = self.expert_count * self.moe_layers;
        if n == 0 {
            0.0
        } else {
            self.expert_bytes as f64 / n as f64
        }
    }

    /// Mistral 5 Nano.
    fn nano(&self) -> bool {
        self.architecture == crate::companions::NEMOCHONK
    }

    /// The tokens one pooled key of the indexer stands for: 4, or 1 for
    /// Mistral 5 Nano, which scores every cell alone (Ares
    /// `pipeline::Indexer::block`).
    fn indexer_block(&self) -> f64 {
        if self.nano() { 1.0 } else { 4.0 }
    }

    /// The context Ares wants when none is named, from 0.2 on
    /// (`Environment::default_contexts`): 262,144 tokens for Qwen4-35B-A3B and
    /// Muse Glimmer 1.5, or 65,536 for each of a *named* number of parallel
    /// requests where that is more, at most the model's own; any other
    /// model's own (Ares `plan::default_wish`).
    fn default_context(&self, named_parallel: Option<u64>) -> u64 {
        const DEFAULT: u64 = 262_144;
        const PER_REQUEST: u64 = 65_536;
        let has_default = self.architecture == crate::companions::MUSE_GLIMMER
            || (self.architecture == "qwen4exp" && self.moe() && self.trained_context == 1_048_576);
        if !has_default {
            return self.trained_context;
        }
        DEFAULT
            .max(named_parallel.unwrap_or(0).saturating_mul(PER_REQUEST))
            .min(self.trained_context)
    }

    /// How much larger a mixture's step buffers and plan overhead are than
    /// Flash-Next's, by the model's width. On Ares e67c0cd (2026-12-06)
    /// Flash-Next, 2560 wide, took 458 MiB of step buffers at 131072 tokens
    /// and Qwen4-35B-A3B, 2048 wide, 362.5 (373 by this).
    fn step_scale(&self) -> f64 {
        match self.embedding_length {
            0 => 1.0,
            width => width as f64 / MOE_STEP_WIDTH,
        }
    }
}

/// What Ares loads of a drafter file. A file that holds the MTP block as the
/// last block of a model (`nextn_predict_layers` 1, as the Flash-Next
/// makers publish it) may also carry a copy of the model's embedding and
/// head, which Ares leaves (Ares `MtpWeights::file_bytes`): only the block
/// counts. Any other drafter file is loaded whole.
pub fn drafter_bytes(drafter: &ModelFacts) -> u64 {
    if drafter.mtp_bytes > 0 {
        drafter.mtp_bytes
    } else {
        drafter.tensor_bytes
    }
}

/// The form Ares loads a DFlash drafter file in (Ares `load/drafters.rs`):
/// as it is, or one of the files it writes of it in four and in two bits,
/// or none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftForm {
    #[default]
    AsIs,
    Q4,
    Q2,
    /// No form fits: Ares loads the model without the drafter.
    Without,
}

impl DraftForm {
    fn title(self) -> &'static str {
        match self {
            DraftForm::AsIs => "as it is",
            DraftForm::Q4 => "in Q4",
            DraftForm::Q2 => "in Q2",
            DraftForm::Without => "left out",
        }
    }
}

/// What a DFlash drafter file is to Ares (Ares `dflash::Config`), and the
/// bytes of its weights on the device in each form Ares may load it in.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DflashShape {
    pub layers: u64,
    pub width: u64,
    pub ff: u64,
    pub heads: u64,
    pub kv_heads: u64,
    pub head_dim: u64,
    /// Tokens of a block: the newest and `block - 1` drafts.
    pub block: u64,
    pub conv_kernel: u64,
    pub conv_group: u64,
    pub rank: u64,
    pub top_k: u64,
    /// The model's layers it reads (`target_layers`).
    pub taps: u64,
    /// The cells before a row it attends (`attention.sliding_window`).
    pub window: u64,
    /// Its weights on the device as the file holds them, and written in four
    /// and in two bits (Ares' arena: every tensor at a multiple of 256
    /// bytes); 0 for a form Ares does not write, as it is not a tenth smaller
    /// than the one before (Ares `worth`).
    pub as_is: u64,
    pub q4: u64,
    pub q2: u64,
}

/// `(values, bytes)` of a block of a GGML type, by its id in the file.
fn ggml_block(kind: u32) -> Option<(u64, u64)> {
    Some(match kind {
        0 | 26 => (1, 4),
        1 | 25 | 30 => (1, 2),
        2 | 20 => (32, 18),
        3 => (32, 20),
        6 => (32, 22),
        7 => (32, 24),
        8 => (32, 34),
        9 => (32, 36),
        10 => (256, 84),
        11 | 21 => (256, 110),
        12 => (256, 144),
        13 => (256, 176),
        14 => (256, 210),
        15 => (256, 292),
        16 | 35 => (256, 66),
        17 => (256, 74),
        18 => (256, 98),
        19 => (256, 50),
        22 => (256, 82),
        23 => (256, 136),
        24 => (1, 1),
        27 | 28 => (1, 8),
        29 => (256, 56),
        34 => (256, 54),
        39 => (32, 17),
        40 => (64, 36),
        41 => (128, 18),
        42 => (64, 18),
        _ => return None,
    })
}

/// The bytes of `tensor` in a drafter written at `level` (`None`: as it
/// is), as Ares writes it (Ares `drafters::Full::ty`): of every matrix
/// (two dimensions, named `.weight`) the first of Q4_K and Q4_0 (Q2_K and
/// Q2_0) whose blocks the rows hold whole, where that takes fewer bits than
/// its type; the rest as it is. The selector's tables and gate and the
/// convolutions' projections steer the draft picks, so Ares writes them in
/// Q8_0 at most (Ares `drafters::dflash_special_ty`, since 38e4f026).
fn drafter_tensor_bytes(tensor: &crate::gguf::TensorInfo, level: Option<DraftForm>) -> u64 {
    let values: u64 = tensor.dims.iter().product();
    let bits = |(v, b): (u64, u64)| 1024 / v * b;
    let (current, current_bits) = match ggml_block(tensor.kind) {
        Some(block) => (values.div_ceil(block.0) * block.1, bits(block)),
        None => (tensor.bytes, u64::MAX),
    };
    let wanted: &[(u64, u64)] = match level {
        Some(DraftForm::Q4) => &[(256, 144), (32, 18)],
        Some(DraftForm::Q2) => &[(256, 84), (64, 18)],
        _ => return current,
    };
    let columns = tensor.dims.first().copied().unwrap_or(0);
    if tensor.name.starts_with("selector") || tensor.name.contains("_conv_proj.") {
        const Q8_0: (u64, u64) = (32, 34);
        return match columns > 0 && columns % Q8_0.0 == 0 && bits(Q8_0) < current_bits {
            true => values / Q8_0.0 * Q8_0.1,
            false => current,
        };
    }
    let matrix = tensor.dims.len() == 2 && tensor.name.ends_with(".weight");
    match wanted.iter().find(|(v, _)| columns > 0 && columns % v == 0) {
        Some(&block) if matrix && bits(block) < current_bits => values / block.0 * block.1,
        _ => current,
    }
}

impl DflashShape {
    /// The shape of a DFlash drafter file (`general.architecture` dflash).
    pub fn from_layout(layout: &GgufLayout) -> Option<Self> {
        if layout.architecture() != Some("dflash") {
            return None;
        }
        let get = |key: &str| layout.u64_key(&format!("dflash.{key}")).unwrap_or(0);
        let taps = layout
            .int_arrays
            .get("dflash.target_layers")
            .map_or(0, |t| t.len() as u64);
        let round = |bytes: u64| bytes.next_multiple_of(256);
        // The fusion `fc` is uploaded in one part per tap.
        let arena = |level: Option<DraftForm>| -> u64 {
            layout
                .tensors
                .iter()
                .map(|t| {
                    let bytes = drafter_tensor_bytes(t, level);
                    match (t.name.as_str(), taps) {
                        ("fc.weight", 1..) => taps * round(bytes / taps),
                        _ => round(bytes),
                    }
                })
                .sum()
        };
        let file = |level: Option<DraftForm>| -> u64 {
            layout
                .tensors
                .iter()
                .map(|t| drafter_tensor_bytes(t, level))
                .sum()
        };
        // Each written form must be a tenth smaller than the one before.
        let full = file(None);
        let q4_bytes = file(Some(DraftForm::Q4));
        let q4 = q4_bytes * 10 <= full * 9;
        let before = if q4 { q4_bytes } else { full };
        let q2 = file(Some(DraftForm::Q2)) * 10 <= before * 9;
        Some(DflashShape {
            layers: get("block_count"),
            width: get("embedding_length"),
            ff: get("feed_forward_length"),
            heads: get("attention.head_count"),
            kv_heads: get("attention.head_count_kv"),
            head_dim: get("attention.key_length"),
            block: get("block_size"),
            conv_kernel: get("conv_kernel_size"),
            conv_group: get("conv_group_size").max(1),
            rank: get("selector_rank"),
            top_k: get("selector_top_k"),
            taps,
            window: get("attention.sliding_window"),
            as_is: arena(None),
            q4: if q4 { arena(Some(DraftForm::Q4)) } else { 0 },
            q2: if q2 { arena(Some(DraftForm::Q2)) } else { 0 },
        })
    }

    /// The weights of `form` on the device.
    pub fn weights(&self, form: DraftForm) -> u64 {
        match form {
            DraftForm::AsIs => self.as_is,
            DraftForm::Q4 => self.q4,
            DraftForm::Q2 => self.q2,
            DraftForm::Without => 0,
        }
    }

    /// The forms in the order Ares tries them when the drafter as it is does
    /// not fit: the larger written one first (Ares `decide`).
    pub fn fallbacks(&self) -> Vec<DraftForm> {
        [DraftForm::Q4, DraftForm::Q2]
            .into_iter()
            .filter(|form| self.weights(*form) > 0)
            .collect()
    }

    /// What the drafter in `form` takes on its device with `setup`, part by
    /// part as Ares' ledger books it (Ares `dflash::bytes_of`).
    pub fn bytes(&self, form: DraftForm, setup: DflashSetup) -> DflashBytes {
        if form == DraftForm::Without {
            return DflashBytes::default();
        }
        let (d, hd) = (self.width, self.head_dim);
        let slots = setup.slots.max(1);
        let cells = self.window + self.block.max(setup.window_rows);
        let kv = self.kv_heads * hd;
        // A ring of K and V in f16 for every layer, per sequence.
        let ring = slots * self.layers * 2 * cells * kv * 2;
        let pass = slots * self.block;
        let drafted = slots * self.block.saturating_sub(1);
        let inject = setup.max_rows;
        let (qd, ff, k) = (self.heads * hd, self.ff, self.top_k);
        let conv_values = d / self.conv_group * self.conv_kernel * 2;
        let widest = d.max(ff).max(qd).max(self.taps * d);
        let rows = pass.max(inject);
        let act = int8_activation_bytes(widest * 8)
            .max(int8_activation_bytes(widest * rows))
            .max(f16_activation_bytes(widest, rows));
        let scratch = [
            pass * d * 4,
            pass * d * 4,
            pass * d * 4,
            pass * conv_values * 4,
            pass * qd * 4,
            pass * kv * 4,
            pass * kv * 4,
            pass * qd * 4,
            pass * d * 4,
            pass * d * 4,
            pass * ff * 4,
            pass * ff * 4,
            drafted * d * 4,
            drafted * setup.head_rows * 4,
            drafted * k * 4,
            drafted * k * 4,
            drafted * self.rank * 4,
            drafted * (k + k * k) * 4,
            drafted * 4,
            drafted * 4,
            inject * d * 4,
            inject * d * 4,
            inject * d * 4,
            inject * kv * 4,
            inject * kv * 4,
            act,
        ]
        .iter()
        .fold(0, |len, bytes| (len + bytes.max(&16)).next_multiple_of(256));
        let records = (setup.max_rows * 8 + pass * 4 + pass * d * 4 + slots * 32 + 1024)
            .next_multiple_of(256);
        DflashBytes {
            weights: self.weights(form),
            ring,
            scratch,
            records,
        }
    }

    /// What Ares' plan counts for the drafter beyond what its ledger then
    /// books, for `setup.slots` sequences: a 64th of its weights in the
    /// plan's margin, and the scratch of a second sequence for every one
    /// (Ares `dense::plan::footprint`).
    pub fn plan_extra(&self, form: DraftForm, setup: DflashSetup) -> u64 {
        if form == DraftForm::Without {
            return 0;
        }
        let at = |slots: u64| self.bytes(form, DflashSetup { slots, ..setup });
        let (one, two, all) = (at(1), at(2), at(setup.slots.max(1)));
        let planned = one.weights
            + one.scratch
            + one.records
            + (two.total() - one.total()) * setup.slots.max(1);
        (planned + one.weights / 64).saturating_sub(all.total())
    }
}

/// How Ares sizes a DFlash drafter on its device (Ares `DrafterSetup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DflashSetup {
    /// Sequences at once (`parallel`).
    pub slots: u64,
    /// Rows of a step (`ubatch-size`).
    pub max_rows: u64,
    /// Rows of the windows of all sequences (`parallel × window`).
    pub window_rows: u64,
    /// Rows of the model's draft head: its vocabulary, or `draft-vocab`.
    pub head_rows: u64,
}

/// A DFlash drafter's reservations in Ares' ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DflashBytes {
    pub weights: u64,
    /// K and V of the last window, per sequence.
    pub ring: u64,
    pub scratch: u64,
    pub records: u64,
}

impl DflashBytes {
    pub fn total(&self) -> u64 {
        self.weights + self.ring + self.scratch + self.records
    }
}

/// Activations of `values` values in Ares' int8 form: the codes, a pair of
/// f32 per group of 32, and an f32 copy (Ares `quant::act::Layout`).
fn int8_activation_bytes(values: u64) -> u64 {
    let pairs_end = values.next_multiple_of(16) + values.div_ceil(32) * 8;
    pairs_end.next_multiple_of(16) + 4 * values
}

/// Activations of `rows` rows of `width` in f16, each row an odd number of
/// lines of 128 bytes apart, and an f32 per row (Ares
/// `Kernels::prefill_activation_bytes`).
fn f16_activation_bytes(width: u64, rows: u64) -> u64 {
    let pitch = ((width * 2).div_ceil(128) + 1) | 1;
    (pitch * 128 * rows).next_multiple_of(16) + 4 * rows
}

/// Reading a model's header costs tens of megabytes, and the editor asks for
/// an estimate on every change: keep the facts per file, keyed by size and
/// modification time.
#[derive(Default)]
struct FactsCache {
    entries: HashMap<PathBuf, (u64, u64, Arc<ModelFacts>)>,
}

static FACTS: Mutex<Option<FactsCache>> = Mutex::new(None);

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((meta.len(), modified))
}

/// Keeps `facts` as those of the file at `path`, as a read would: tests give
/// a drafter its facts without writing its tensors.
#[cfg(test)]
pub(crate) fn remember_facts(path: &Path, facts: ModelFacts) {
    let (size, modified) = file_stamp(path).expect("the file is there");
    FACTS
        .lock()
        .unwrap()
        .get_or_insert_with(FactsCache::default)
        .entries
        .insert(path.to_path_buf(), (size, modified, Arc::new(facts)));
}

pub fn model_facts(path: &Path) -> anyhow::Result<Arc<ModelFacts>> {
    let (size, modified) =
        file_stamp(path).ok_or_else(|| anyhow::anyhow!("{} not found", path.display()))?;
    {
        let cache = FACTS.lock().unwrap();
        if let Some((s, m, facts)) = cache.as_ref().and_then(|c| c.entries.get(path))
            && *s == size
            && *m == modified
        {
            return Ok(facts.clone());
        }
    }
    let facts = Arc::new(ModelFacts::from_layout(&read_layout(path)?));
    let mut cache = FACTS.lock().unwrap();
    cache
        .get_or_insert_with(FactsCache::default)
        .entries
        .insert(path.to_path_buf(), (size, modified, facts.clone()));
    Ok(facts)
}

// ---------------------------------------------------------------------------
// Inputs from a configuration

/// The settings that move memory use, with Ares' defaults filled in.
#[derive(Debug, Clone, Serialize)]
pub struct Inputs {
    pub context: Option<u64>,
    pub parallel: u64,
    pub kv: (String, String),
    /// The format of the indexer's pooled keys (`keys`): f32 or f16.
    pub keys: String,
    pub mtp: bool,
    pub drafter_file_bytes: u64,
    /// Experts inside the drafter files (Flash-Next's MTP block); they take
    /// expert slots.
    pub drafter_expert_bytes: u64,
    pub model_drafter: bool,
    /// A dense model's DFlash drafter file, and the form Ares loads it in
    /// (`estimate` decides it by what fits, as Ares does).
    pub dflash: Option<DflashShape>,
    pub dflash_form: DraftForm,
    pub draft_rows: u64,
    pub ubatch: u64,
    pub window: u64,
    pub projector_bytes: u64,
    pub image_max_tokens: u64,
    pub projector_in_vram: bool,
    pub cache: bool,
    pub ram_limit: Option<u64>,
}

/// Parses a size such as 16G, 512M, 1.5GiB or a plain number of bytes, in
/// binary units as Ares reads them.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let unit = unit.trim().to_ascii_lowercase();
    let unit = unit.trim_end_matches("ib").trim_end_matches('b');
    let factor = match unit {
        "" => 1u64,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return None,
    };
    Some((number * factor as f64) as u64)
}

fn text_option(options: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    match options.get(key)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(items) => {
            let joined: Vec<String> = items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            (!joined.is_empty()).then(|| joined.join(","))
        }
        _ => None,
    }
}

fn number_option(options: &BTreeMap<String, Value>, key: &str) -> Option<u64> {
    let value = options.get(key)?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Lines of a draft-vocabulary file that name a token.
fn count_tokens(path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .count() as u64,
    )
}

impl Inputs {
    pub fn from_options(
        options: &BTreeMap<String, Value>,
        facts: &ModelFacts,
        base: Option<&Path>,
        notes: &mut Vec<String>,
    ) -> Self {
        let path = |value: &str| expand_path(value, base);
        let kv = text_option(options, "kv").unwrap_or_else(|| "q8".into());
        let kv = match kv.split_once(',') {
            Some((k, v)) => (k.trim().to_owned(), v.trim().to_owned()),
            None => (kv.clone(), kv),
        };
        let drafters = text_option(options, "drafters");
        let mut mtp = false;
        let mut drafter_file_bytes = 0;
        let mut drafter_expert_bytes = 0;
        let mut model_drafter = false;
        let mut dflash = None;
        match drafters.as_deref() {
            None => {
                // Ares measures at the first load what drafts. Which one wins
                // is not known here: a dense model is counted with the block
                // in its file, a mixture without a drafter.
                mtp = facts.mtp_bytes > 0 && !facts.moe();
                model_drafter = mtp;
            }
            Some(list) => {
                for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    match item {
                        "none" => {}
                        "mtp" => {
                            mtp = facts.mtp_bytes > 0;
                            model_drafter |= mtp;
                            // A mixture's own block drafts as a drafter file
                            // would: its dense part and buffers, its experts
                            // in slots of their own.
                            if mtp && facts.moe() {
                                drafter_file_bytes += facts.mtp_bytes;
                                drafter_expert_bytes += facts.mtp_expert_bytes;
                            }
                        }
                        // Ares downloads the model's DFlash2 drafter at the
                        // first load; its size is not known before. A
                        // mixture's drafter costs are its MTP block's, so
                        // none is counted there; the 27B's drafting buffers
                        // are the same for any drafter.
                        "dflash" => {
                            model_drafter |= !facts.moe();
                            notes.push(
                                "The DFlash drafter Ares downloads (dflash) is not counted: its size is known only once it is there.".into(),
                            );
                        }
                        file => match model_facts(&path(file)) {
                            // A dense model's DFlash drafter is sized as
                            // Ares sizes it, in the form that fits
                            // (`estimate_facts`), with no rows of the token
                            // table: those are the MTP block's.
                            Ok(drafter) if drafter.dflash.is_some() && !facts.moe() => {
                                dflash = drafter.dflash.clone();
                                model_drafter = true;
                            }
                            Ok(drafter) => {
                                drafter_file_bytes += drafter_bytes(&drafter);
                                drafter_expert_bytes +=
                                    drafter.expert_bytes + drafter.mtp_expert_bytes;
                                model_drafter = true;
                            }
                            Err(error) => notes.push(format!("Drafter {file}: {error}.")),
                        },
                    }
                }
            }
        }
        // A mixture's DFlash drafter on a GPU of its own (`draft-device`)
        // takes nothing of the model's GPU; the MTP block stays (Ares
        // refuses to move it).
        if let Some(device) = text_option(options, "draft-device")
            && facts.moe()
            && !device.eq_ignore_ascii_case("head")
        {
            notes.push(format!(
                "The drafter runs on GPU {device} (draft-device): its memory there is not counted."
            ));
            if mtp {
                drafter_file_bytes = facts.mtp_bytes;
                drafter_expert_bytes = facts.mtp_expert_bytes;
            } else {
                drafter_file_bytes = 0;
                drafter_expert_bytes = 0;
                model_drafter = false;
            }
        }
        let draft_rows = if model_drafter {
            text_option(options, "draft-vocab")
                .and_then(|file| count_tokens(&path(&file)))
                .unwrap_or(facts.vocab)
        } else {
            0
        };
        let window =
            number_option(options, "window").unwrap_or(match (model_drafter, facts.moe()) {
                (false, _) => 1,
                (true, true) => 4,
                (true, false) => 8,
            });
        let projector = text_option(options, "mmproj");
        let projector_bytes = match &projector {
            Some(file) => match model_facts(&path(file)) {
                Ok(p) => p.tensor_bytes,
                Err(error) => {
                    notes.push(format!("Image projector: {error}."));
                    0
                }
            },
            None => 0,
        };
        Inputs {
            context: number_option(options, "context").filter(|c| *c > 0),
            parallel: number_option(options, "parallel").unwrap_or(4).max(1),
            kv,
            // Ares keeps a mixture's in f16 since f30e04b, where the option
            // went; a dense model's stay in f32. A configuration on an older
            // build may still name them.
            keys: text_option(options, "keys")
                .unwrap_or_else(|| if facts.moe() { "f16" } else { "f32" }.into()),
            mtp,
            drafter_file_bytes,
            drafter_expert_bytes,
            model_drafter,
            dflash,
            dflash_form: DraftForm::AsIs,
            draft_rows,
            ubatch: number_option(options, "ubatch-size").unwrap_or(512).max(8),
            window,
            projector_bytes,
            image_max_tokens: number_option(options, "image-max-tokens").unwrap_or(
                if facts.architecture == crate::companions::MUSE_GLIMMER {
                    1024
                } else if facts.nano() {
                    3025
                } else {
                    4096
                },
            ),
            projector_in_vram: text_option(options, "mmproj-weights").as_deref() == Some("vram"),
            cache: text_option(options, "cache").is_some(),
            ram_limit: text_option(options, "ram").and_then(|s| parse_size(&s)),
        }
    }
}

// ---------------------------------------------------------------------------
// The formula

/// Bytes per token and key value of an indexer's pooled keys: Ares pools one
/// key of 128 values per block of 4 tokens (`IndexerShape::block`; of 1 for
/// Mistral 5 Nano), in f32 (4 bytes a value) for a dense model and f16 (2) for
/// a mixture, whatever the K/V format; the MTP block's keys follow the same
/// format.
pub fn indexer_key_bytes(keys: &str, block_tokens: f64) -> f64 {
    match keys {
        "f16" => 2.0 / block_tokens,
        _ => 4.0 / block_tokens,
    }
}

/// Bytes per stored K or V element, measured (2026-11-29, Qwen3.8 27B and
/// Flash-Next): q8 1.033 (34.3 MiB per 1000 tokens on the 27B), q6 0.813
/// (27.0), q4 0.578 (19.2; Flash-Next the same), f16 2.0 on Flash-Next (the
/// 27B logged 63.6 MiB, 4 % less). q7 and q5 lie between, by the bits.
pub fn kv_element_bytes(format: &str) -> f64 {
    match format {
        "f16" => 2.0,
        "q8" => 1.0331,
        "q7" => 0.938,
        "q6" => 0.8131,
        "q5" => 0.6957,
        "q4" => 0.5783,
        _ => 1.0331,
    }
}

/// Flash-Next's step buffers on the GPU at 512 rows without the context's
/// share, MiB: 458 at 131072 tokens with K/V in q8 on Ares e67c0cd, less
/// `MOE_STEP_PER_TOKEN` of each token. The tiled formats (q7 to q4) took
/// 2.11 times as much on Ares 192928b (1012 MiB to 495.7) and are taken to
/// still; f16 took the same as q8.
fn moe_step_buffers(k_format: &str) -> f64 {
    let base = 458.0 - MOE_STEP_PER_TOKEN * 131_072.0 / MIB as f64;
    match k_format {
        "q7" | "q6" | "q5" | "q4" => base * 2.11,
        _ => base,
    }
}

/// The same for Mistral 5 Nano, MiB: Ares booked 636 at 1,048,576 tokens and
/// 444 at 262,144 (Ares `docs/dev/experiments/mistral-5-nano.md`), which is
/// `MOE_STEP_PER_TOKEN` a token and this. Less than its width would suggest.
const NANO_STEP_BUFFERS: f64 = 380.0;

/// The most rows a mixture's steps take in memory it keeps: Ares' default on
/// the cards measured. A larger `ubatch-size` borrows its scratch from the
/// expert slots while a prompt is read (prometheion/ares#410).
const MOE_OWN_ROWS: u64 = 512;

/// The rows of a mixture's own step buffers for this `ubatch-size`.
fn moe_own_rows(ubatch: u64) -> u64 {
    ubatch.clamp(64, MOE_OWN_ROWS)
}

/// A mixture's step buffers grow by this much per token of context: Ares
/// took 471.7 MiB for Flash-Next at 32768 tokens and 495.7 at 131072, and
/// 362.5 to 586.5 MiB for Qwen4-35B-A3B from 131072 to 1048576: 256 bytes.
const MOE_STEP_PER_TOKEN: f64 = 256.0;
/// Flash-Next's width, the measure of `ModelFacts::step_scale`.
const MOE_STEP_WIDTH: f64 = 2560.0;

/// The same in page-locked RAM, MiB: 47.4 in q8 and f16, 225.5 in q4.
fn moe_ram_step_buffers(k_format: &str) -> f64 {
    match k_format {
        "q7" | "q6" | "q5" | "q4" => 225.5,
        _ => 47.4,
    }
}

/// What a mixture's plan keeps from its room for expert slots beyond what
/// the estimate counts, at Flash-Next's width (`ModelFacts::step_scale`).
/// Fitted to six loads on Ares e67c0cd (2026-12-06): Flash-Next and
/// Qwen4-35B-A3B at 90112 to 1048576 tokens. A slot holds an average expert:
/// Ares sizes each layer's slots for its own experts.
const MOE_SLOT_OVERHEAD: f64 = 0.58 * GIB as f64;
/// Every layer keeps the experts a decode step can pick in VRAM and RAM
/// together: 8 rows (the CUDA kernels' `MAX_BATCH`) of the experts a row
/// picks, and 8 free slots (Ares `expert_store::Floors`, `VRAM_RESERVE`).
/// What the VRAM slots do not hold of that, the RAM tier keeps however small
/// it gets, so it is RAM the context cannot have.
const MOE_STEP_ROWS: u64 = 8;
const MOE_FREE_SLOTS: u64 = 8;
/// Tokens in one page of Ares' K and V pools (Ares `plan::CELLS_PER_PAGE`).
const CELLS_PER_PAGE: u64 = 128;
/// The tokens of a mixture's context whose K and V stay in VRAM: page 0
/// alone (Ares `plan::NEAR_PAGES`, prometheion/ares#201). The rest lies in
/// page-locked RAM as the sequences grow into it; the indexer keys of every
/// page stay in VRAM.
const MOE_NEAR_TOKENS: u64 = CELLS_PER_PAGE;
/// Without a named context, a mixture's indexer keys take at most half of the
/// VRAM above the slots' floor (Ares `plan::KEYS_SHARE`).
const MOE_KEYS_SHARE: f64 = 2.0;
/// The least context Ares serves a model with when it chose the context
/// itself (Ares `plan::SINGLE_DEVICE_MIN_CONTEXT`); a named one may be less.
const MOE_LEAST_CONTEXT: u64 = 8192;
/// A mixture's MTP block per token: K, V and indexer keys, of which only the
/// keys stay in VRAM. Ares measured 90.1 MiB at 131072 tokens for Flash-Next
/// and 720 MiB at 1048576 for Qwen4-35B-A3B, which fell to 128 MiB once K and
/// V moved to RAM (prometheion/ares#201); the keys were in f32, and f16
/// halves them (`indexer_key_bytes`).
const MOE_MTP_STATE_PER_TOKEN: f64 = 720.0;
const MOE_MTP_KEYS_PER_TOKEN: f64 = 128.0;
/// What Ares books as "the step record and read-back" for Flash-Next: the
/// record of a step of the prompt batch (32,768 rows) and the read-back
/// buffers. Ares reported 920.5 MiB on a 12 GB card (2026-11-30).
const MOE_STEP_RECORD: u64 = 921 * MIB;

/// The RAM the expert tier never gives back: per layer, a step's slots less
/// those VRAM holds (at least a row's picks and the free ones), at least two.
fn moe_ram_floor(facts: &ModelFacts, vram_slots: u64) -> u64 {
    let layers = facts.moe_layers.max(1);
    let step = (MOE_STEP_ROWS * facts.experts_used + MOE_FREE_SLOTS).min(facts.expert_count);
    let least = (facts.experts_used + MOE_FREE_SLOTS).min(step);
    let in_vram = (vram_slots / layers).max(least).min(step);
    let per_layer = step.saturating_sub(in_vram).max(2);
    ((per_layer * layers) as f64 * facts.expert_size()) as u64
}

/// The context Ares gives a mixture that was named none (`plan::key_pages`
/// with `KEYS_SHARE`, then `ContextPlan::new`): the model's own, or as many
/// pages as their indexer keys fit in half of `above_floor` (the room for
/// slots above the slots' floor), in whole thousands of tokens (1024).
fn moe_default_context(above_floor: f64, keys_per_token: f64, parallel: u64, trained: u64) -> u64 {
    let key_page = keys_per_token * CELLS_PER_PAGE as f64;
    if key_page <= 0.0 {
        return trained;
    }
    let pages = (above_floor.max(0.0) / MOE_KEYS_SHARE / key_page) as u64;
    let fits = pages.saturating_sub(parallel) * CELLS_PER_PAGE;
    if fits >= trained {
        trained
    } else if fits >= 2048 {
        fits / 1024 * 1024
    } else {
        fits
    }
}

/// What each request keeps on the GPU (recurrent state, or a sliding
/// model's ring) at Ares' defaults with the K/V format `kv`.
pub fn state_per_request(facts: &ModelFacts, kv: &str) -> u64 {
    let options = BTreeMap::from([("kv".to_owned(), Value::from(kv))]);
    let inputs = Inputs::from_options(&options, facts, None, &mut Vec::new());
    formula(facts, &inputs).recurrent as u64
}

/// What a model keeps per request, for the estimate's labels.
pub fn state_name(facts: &ModelFacts) -> &'static str {
    if facts.recurrent_layers == 0 && facts.sliding_layers > 0 {
        "sliding-window K/V"
    } else {
        "recurrent state"
    }
}

/// Whether a K/V format keeps a mean per tile (q7 to q4), and so exact
/// entries (Ares `KvFormat::has_mean`).
fn tiled(format: &str) -> bool {
    matches!(format, "q7" | "q6" | "q5" | "q4")
}

/// The cells of one sequence's ring for the sliding-window layers, or 0
/// when they keep their K and V in the full-context pages (Ares
/// `Shape::ring_pages`): the window's pages, the pages a step of `ubatch`
/// rows spans and one guard page. A tiled format keeps exact entries, which
/// a ring does not hold, and a context no larger than the ring keeps the
/// pages.
fn ring_cells(facts: &ModelFacts, inputs: &Inputs) -> u64 {
    if facts.sliding_layers == 0 || tiled(&inputs.kv.0) || tiled(&inputs.kv.1) {
        return 0;
    }
    let pages = facts.sliding_window.div_ceil(CELLS_PER_PAGE)
        + inputs.ubatch.max(1).div_ceil(CELLS_PER_PAGE)
        + 1;
    let context = inputs.context.unwrap_or(facts.trained_context);
    if pages < context.div_ceil(CELLS_PER_PAGE) {
        pages * CELLS_PER_PAGE
    } else {
        0
    }
}

/// Memory of one configuration by purpose, before the context is chosen.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Parts {
    /// Model weights on the GPU (without the drafter).
    pub weights: f64,
    /// MTP block, drafter files, vocabulary rows on the GPU.
    pub drafter: f64,
    /// K and V for one token of context.
    pub kv_per_token: f64,
    /// A mixture's indexer keys for one token; they stay in VRAM.
    pub indexer_per_token: f64,
    /// A mixture's MTP block: its indexer keys for one token, which stay in
    /// VRAM.
    pub drafter_per_token: f64,
    /// A mixture's MTP block: its K and V for one token, in page-locked RAM
    /// with the model's.
    pub drafter_kv_per_token: f64,
    /// Recurrent state of one sequence.
    pub recurrent: f64,
    /// Step scratch, draft windows and small buffers.
    pub buffers: f64,
    /// The image tower's scratch (and the projector, when it stays in VRAM).
    pub images: f64,
}

pub fn formula(facts: &ModelFacts, inputs: &Inputs) -> Parts {
    let token_embd = facts.token_embd_bytes as f64;
    let rows = if facts.vocab > 0 {
        token_embd * inputs.draft_rows.min(facts.vocab) as f64 / facts.vocab as f64
    } else {
        0.0
    };
    // The token table is not on the GPU (the 27B keeps it in RAM; Flash-Next
    // measured 3.85 GiB of dense weights without it). Experts are placed
    // apart, and the n-gram table is read from the SSD.
    let weights = facts.tensor_bytes as f64
        - token_embd
        - facts.mtp_bytes as f64
        - facts.expert_bytes as f64
        - facts.ngram_table_bytes as f64;
    let mib = MIB as f64;
    let drafter = if facts.moe() {
        // Flash-Next's MTP block file: its dense part and its experts (which
        // take expert slots) plus buffers of its own, measured 41.9, 56.4
        // and 75.7 MiB for 1, 4 and 8 parallel requests. Its K, V and keys
        // are `drafter_per_token`. It drafts from the model's own head.
        if inputs.model_drafter {
            inputs.drafter_file_bytes as f64 + (37.1 + 4.83 * inputs.parallel as f64) * mib
        } else {
            0.0
        }
    } else {
        let mtp = if inputs.mtp {
            facts.mtp_bytes as f64
        } else {
            0.0
        };
        // The rows of the token table the draft chain picks stay on the
        // device for an MTP block only (Ares `Placement::kept_rows`); a
        // DFlash drafter drafts from the model's head.
        let rows = if inputs.mtp || inputs.drafter_file_bytes > 0 {
            rows
        } else {
            0.0
        };
        mtp + inputs.drafter_file_bytes as f64 + rows + inputs.dflash_bytes().total() as f64
    };
    // A mixture's MTP block keeps its K and V apart (`drafter_kv_per_token`).
    let layers = facts.attention_layers
        + if inputs.mtp && !facts.moe() {
            facts.mtp_attention_layers
        } else {
            0
        };
    let kv_per_cell = facts.kv_heads as f64
        * (facts.key_length as f64 * kv_element_bytes(&inputs.kv.0)
            + facts.value_length as f64 * kv_element_bytes(&inputs.kv.1));
    // Sliding layers with a ring keep it per sequence, not in the pages.
    let ring = ring_cells(facts, inputs);
    let ringed = if ring > 0 { facts.sliding_layers } else { 0 };
    let kv_per_token = layers.saturating_sub(ringed) as f64 * kv_per_cell;
    let indexer_per_token = (facts.indexer_layers * facts.indexer_key_length) as f64
        * indexer_key_bytes(&inputs.keys, facts.indexer_block());
    // A mixture's MTP block per token: its indexer keys, and its K and V.
    let (block_keys, block_kv) = if !facts.moe() || !inputs.model_drafter {
        (0.0, 0.0)
    } else if facts.nano() {
        // One attention layer like the model's own.
        (
            facts.indexer_key_length as f64
                * indexer_key_bytes(&inputs.keys, facts.indexer_block()),
            kv_per_cell,
        )
    } else {
        (
            MOE_MTP_KEYS_PER_TOKEN * indexer_key_bytes(&inputs.keys, 4.0)
                / indexer_key_bytes("f32", 4.0),
            MOE_MTP_STATE_PER_TOKEN - MOE_MTP_KEYS_PER_TOKEN,
        )
    };
    let recurrent = (facts.recurrent_layers * facts.recurrent_bytes_per_layer) as f64
        + (ring * ringed) as f64 * kv_per_cell;
    // Measured on the 27B: 244.5 MiB of step scratch at 512 rows, 3.4 MiB per
    // draft-window row and sequence, and small buffers. Flash-Next: 495.7 MiB
    // of step buffers at 512 rows.
    let buffers = if facts.moe() {
        let scale = if facts.nano() {
            NANO_STEP_BUFFERS / moe_step_buffers("q8")
        } else {
            facts.step_scale()
        };
        moe_step_buffers(&inputs.kv.0) * scale * mib * moe_own_rows(inputs.ubatch) as f64 / 512.0
    } else {
        25.0 * mib
        + 244.5 * mib * inputs.ubatch as f64 / 512.0
        + if inputs.model_drafter {
            3.4 * mib * (inputs.window * inputs.parallel) as f64
        } else {
            0.0
        }
            // Every sequence after the first adds 19.5 MiB of step scratch
            // (measured with 2 sequences).
            + 19.5 * mib * inputs.parallel.saturating_sub(1) as f64
            // The tiled formats (q7 to q4) take 36.5 MiB more step scratch
            // and keep 72 to 80 MiB more exact K/V entries (measured q4, q6).
            + if tiled(&inputs.kv.0) {
                112.5 * mib
            } else {
                0.0
            }
    };
    let images = if inputs.projector_bytes > 0 {
        // Qwen's tower: 190.9 MiB at 1024 rows (measured), about 340 MiB at
        // 4096; Muse Glimmer's 267 and 525 MiB (Ares docs).
        let (fixed, per_row) = if facts.architecture == crate::companions::MUSE_GLIMMER {
            (181.0, 0.084)
        } else if facts.nano() {
            // 684 MiB at its default of 3025 rows, the one size Ares measured:
            // the part that grows with the rows is taken to be Muse Glimmer's.
            (430.0, 0.084)
        } else {
            (141.2, 0.0485)
        };
        fixed * mib
            + per_row * mib * inputs.image_max_tokens as f64
            + if inputs.projector_in_vram {
                inputs.projector_bytes as f64
            } else {
                0.0
            }
    } else {
        0.0
    };
    Parts {
        weights: weights.max(0.0),
        drafter,
        kv_per_token,
        indexer_per_token,
        drafter_per_token: block_keys,
        drafter_kv_per_token: block_kv,
        recurrent,
        buffers,
        images,
    }
}

// ---------------------------------------------------------------------------
// Measured loads

/// What Ares logged while loading one model file.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MeasuredLoad {
    pub model_path: String,
    pub file_bytes: u64,
    pub measured_at: u64,
    pub device_name: Option<String>,
    pub cuda_total: Option<u64>,
    pub engine_held: Option<u64>,
    pub plan_may_take: Option<u64>,
    pub context: Option<u64>,
    pub parallel: Option<u64>,
    pub kv: Option<(String, String)>,
    /// The format of the indexer's pooled keys, where the plan names it
    /// (Ares 31ab584 on); earlier builds kept them in f32.
    pub keys: Option<String>,
    pub mtp: Option<bool>,
    pub draft_rows: Option<u64>,
    pub window: Option<u64>,
    pub image_rows: Option<u64>,
    pub projector_in_vram: Option<bool>,
    pub weights: Option<u64>,
    pub kv_per_1000: Option<u64>,
    pub recurrent_per_sequence: Option<u64>,
    pub images: Option<u64>,
    pub taken: Option<u64>,
    /// A dense model: what Ares' plan counted, a little above what it then
    /// took.
    #[serde(default)]
    pub planned: Option<u64>,
    pub ram_step_buffers: Option<u64>,
    pub ram_embedding: Option<u64>,
    pub ram_transit: Option<u64>,
    pub ram_projector: Option<u64>,
    /// Flash-Next: the VRAM Ares' plan leaves for expert slots once the
    /// context has its share ("room for expert slots").
    #[serde(default)]
    pub moe_slot_room: Option<u64>,
    /// A mixture: the slots for experts Ares made, and the bytes they take
    /// ("8480 slots for experts in 9.69 GiB"). Fewer than the average expert
    /// fits in the room: a slot holds the largest expert of its layer.
    #[serde(default)]
    pub moe_slots: Option<u64>,
    #[serde(default)]
    pub moe_slot_bytes: Option<u64>,
    /// Flash-Next: rows of a step ("steps of up to N rows").
    #[serde(default)]
    pub moe_ubatch: Option<u64>,
    /// A mixture: the tokens whose K and V Ares kept in VRAM. Page 0 alone
    /// since prometheion/ares#201; before it the first pages of a share of
    /// the room. A load without it is not used to calibrate.
    #[serde(default)]
    pub kv_near_tokens: Option<u64>,
    /// A dense model drafted with a DFlash drafter ("drafts from the DFlash
    /// drafter"). Its memory is not in the device's weights but in the
    /// ledger's reservations, `dflash_ledger`.
    #[serde(default)]
    pub dflash: bool,
    /// The DFlash drafter's reservations in the device's ledger, in the
    /// form Ares loaded it in.
    #[serde(default)]
    pub dflash_ledger: Option<DflashBytes>,
}

impl MeasuredLoad {
    fn complete(&self) -> bool {
        self.weights.is_some() && self.taken.is_some() && self.kv_per_1000.is_some()
    }

    /// The lines every load has whose figures are missing here: Ares may have
    /// reworded them.
    fn missing_lines(&self) -> Vec<&'static str> {
        let mixture = self.moe_slot_room.is_some();
        [
            ("device 0: … a plan may take", self.plan_may_take.is_none()),
            ("plan: context of", self.context.is_none()),
            ("plan: K in", self.kv.is_none()),
            (
                "estimate, device 0: dense weights",
                mixture && (self.weights.is_none() || self.kv_per_1000.is_none()),
            ),
            (
                "device 0: the ledger holds",
                self.dflash && self.dflash_ledger.is_none(),
            ),
        ]
        .into_iter()
        .filter_map(|(line, missing)| missing.then_some(line))
        .collect()
    }

    /// The settings this load ran with, as estimate inputs.
    fn inputs(&self, facts: &ModelFacts) -> Inputs {
        let kv = self.kv.clone().unwrap_or(("q8".into(), "q8".into()));
        let mtp = self.mtp.unwrap_or(false);
        Inputs {
            context: self.context,
            parallel: self.parallel.unwrap_or(1),
            kv,
            keys: self.keys.clone().unwrap_or_else(|| "f32".into()),
            mtp,
            drafter_file_bytes: 0,
            drafter_expert_bytes: 0,
            model_drafter: self.draft_rows.is_some() || mtp || self.dflash,
            dflash: None,
            dflash_form: DraftForm::AsIs,
            draft_rows: self.draft_rows.unwrap_or(0),
            ubatch: 512,
            window: self.window.unwrap_or(1),
            projector_bytes: if self.images.is_some() {
                self.ram_projector.unwrap_or(1)
            } else {
                0
            },
            image_max_tokens: self.image_rows.unwrap_or(4096),
            projector_in_vram: self.projector_in_vram.unwrap_or(false),
            cache: self.ram_transit.is_some(),
            ram_limit: None,
        }
        .with_facts(facts)
    }
}

impl Inputs {
    /// How Ares sizes a DFlash drafter with these settings.
    pub fn dflash_setup(&self) -> DflashSetup {
        DflashSetup {
            slots: self.parallel,
            max_rows: self.ubatch,
            window_rows: self.parallel * self.window,
            head_rows: self.draft_rows,
        }
    }

    /// The DFlash drafter's reservations in the form it is loaded in.
    pub fn dflash_bytes(&self) -> DflashBytes {
        self.dflash
            .as_ref()
            .map(|shape| shape.bytes(self.dflash_form, self.dflash_setup()))
            .unwrap_or_default()
    }

    /// What Ares' plan counts for the DFlash drafter beyond its reservations.
    pub fn dflash_plan_extra(&self) -> u64 {
        self.dflash.as_ref().map_or(0, |shape| {
            shape.plan_extra(self.dflash_form, self.dflash_setup())
        })
    }

    /// The same settings with the DFlash drafter in `form`; left out, the
    /// model drafts with what else it has, or not at all.
    pub fn with_dflash_form(&self, form: DraftForm) -> Self {
        let mut inputs = self.clone();
        inputs.dflash_form = form;
        if form == DraftForm::Without {
            inputs.dflash = None;
            inputs.model_drafter = inputs.mtp || inputs.drafter_file_bytes > 0;
        }
        inputs
    }

    fn with_facts(mut self, facts: &ModelFacts) -> Self {
        if self.draft_rows > facts.vocab {
            self.draft_rows = facts.vocab;
        }
        self
    }
}

/// What Ares' plan counts for a dense model's draft windows beyond what the
/// formula counts of them as taken (3.4 MiB a row, measured on the 27B):
/// the plan grows only by the logits of the windows' rows, over the width
/// and the whole head (Ares `dense::plan::footprint`, `logit_rows`). It
/// moves the plan's margin when a configuration drafts and the measured
/// load did not, or the other way round.
fn window_plan_extra(facts: &ModelFacts, inputs: &Inputs) -> f64 {
    if facts.moe() || !inputs.model_drafter {
        return 0.0;
    }
    let rows = inputs.window * inputs.parallel;
    let planned = rows.saturating_sub(inputs.parallel) as f64
        * 4.0
        * (facts.embedding_length + facts.vocab) as f64;
    planned - 3.4 * MIB as f64 * rows as f64
}

/// Corrections from a measured load: the difference between what Ares took
/// and what the formula says for the same settings.
#[derive(Debug, Clone, Copy, Default)]
struct Calibration {
    weights: f64,
    kv_scale: f64,
    recurrent: f64,
    buffers: f64,
    images: f64,
    /// What the measured DFlash drafter's reservations came to beyond the
    /// formula's for the same drafter and settings.
    drafter: f64,
    /// How far Ares' plan came above what the load took, less what the
    /// plan counts for a DFlash drafter beyond its reservations and for
    /// draft windows beyond what the formula counts of them
    /// ([`window_plan_extra`]).
    margin: Option<f64>,
}

/// `dflash` is the DFlash drafter of the estimate: when the measured load
/// drafted with it, its reservations calibrate the drafter.
fn calibrate(
    facts: &ModelFacts,
    measured: &MeasuredLoad,
    dflash: Option<&DflashShape>,
) -> Option<Calibration> {
    // A DFlash drafter is in no part Ares logs but the ledger: without the
    // ledger its memory would pass for step buffers.
    if !measured.complete() || (measured.dflash && measured.dflash_ledger.is_none()) {
        return None;
    }
    let inputs = measured.inputs(facts);
    let formula = formula(facts, &inputs);
    let weights = measured.weights? as f64;
    let kv_per_token = measured.kv_per_1000? as f64 / 1000.0;
    let recurrent = measured
        .recurrent_per_sequence
        .map(|r| r as f64)
        .unwrap_or(formula.recurrent);
    let images = measured.images.map(|i| i as f64).unwrap_or(formula.images);
    let context = measured.context.unwrap_or(0) as f64;
    let buffers = measured.taken? as f64
        - weights
        - kv_per_token * context
        - recurrent * inputs.parallel as f64
        - images
        - measured.dflash_ledger.map_or(0.0, |l| l.total() as f64);
    // The measured drafter in the form whose weights it booked, set against
    // the formula for the same settings; another drafter calibrates nothing
    // of it, and its plan is taken to keep a 64th of its weights.
    let (drafter, plan_extra) = match measured.dflash_ledger {
        Some(ledger) => {
            let setup = inputs.dflash_setup();
            let same = dflash.and_then(|shape| {
                [DraftForm::AsIs, DraftForm::Q4, DraftForm::Q2]
                    .into_iter()
                    .find(|form| {
                        let w = shape.weights(*form) as f64;
                        w > 0.0 && (w - ledger.weights as f64).abs() <= 0.01 * w
                    })
                    .map(|form| (shape, form))
            });
            match same {
                Some((shape, form)) => (
                    ledger.total() as f64 - shape.bytes(form, setup).total() as f64,
                    shape.plan_extra(form, setup),
                ),
                None => (0.0, ledger.weights / 64),
            }
        }
        None => (0.0, 0),
    };
    Some(Calibration {
        drafter,
        margin: measured
            .planned
            .and_then(|planned| planned.checked_sub(measured.taken?))
            .map(|margin| margin as f64 - plan_extra as f64 - window_plan_extra(facts, &inputs)),
        // Weights include the drafter as Ares counts them.
        weights: weights - (formula.weights + formula.drafter),
        kv_scale: if formula.kv_per_token > 0.0 {
            kv_per_token / formula.kv_per_token
        } else {
            1.0
        },
        recurrent: recurrent - formula.recurrent,
        buffers: buffers - formula.buffers,
        images: images - formula.images,
    })
}

fn apply(parts: Parts, c: &Calibration) -> Parts {
    Parts {
        weights: (parts.weights + c.weights).max(0.0),
        drafter: parts.drafter,
        kv_per_token: parts.kv_per_token * c.kv_scale,
        indexer_per_token: parts.indexer_per_token,
        drafter_per_token: parts.drafter_per_token,
        drafter_kv_per_token: parts.drafter_kv_per_token,
        recurrent: (parts.recurrent + c.recurrent).max(0.0),
        buffers: (parts.buffers + c.buffers).max(16.0 * MIB as f64),
        images: if parts.images > 0.0 {
            (parts.images + c.images).max(0.0)
        } else {
            0.0
        },
    }
}

/// Measured loads per model file, saved in the state directory.
pub struct Profiles {
    path: PathBuf,
    loads: Mutex<BTreeMap<String, MeasuredLoad>>,
    /// Loads the recorder read from the supervised Ares' log, and the lines
    /// whose figures the latest one lacked.
    reading: Mutex<(u64, Vec<&'static str>)>,
}

impl Profiles {
    pub fn open(path: PathBuf) -> Self {
        let loads = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path,
            loads: Mutex::new(loads),
            reading: Mutex::default(),
        }
    }

    /// How many loads were read from Ares' log since Easy-Ares started, and
    /// the lines the latest one lacked, for `logwatch`.
    pub fn reading(&self) -> (u64, Vec<&'static str>) {
        self.reading.lock().unwrap().clone()
    }

    fn note_read(&self, missing: Vec<&'static str>) {
        let mut reading = self.reading.lock().unwrap();
        *reading = (reading.0 + 1, missing);
    }

    pub fn get(&self, model_path: &str) -> Option<MeasuredLoad> {
        self.loads.lock().unwrap().get(model_path).cloned()
    }

    pub fn all(&self) -> BTreeMap<String, MeasuredLoad> {
        self.loads.lock().unwrap().clone()
    }

    pub fn record(&self, load: MeasuredLoad) {
        let mut loads = self.loads.lock().unwrap();
        loads.insert(load.model_path.clone(), load);
        if let Ok(text) = serde_json::to_string_pretty(&*loads)
            && let Err(error) = crate::util::atomic_write(&self.path, text.as_bytes())
        {
            tracing::warn!("saving memory profiles: {error}");
        }
    }
}

// ---------------------------------------------------------------------------
// Reading Ares' load log

/// The message of a log line, in Ares' json or text format, and the `path`
/// field when there is one.
fn message_of(line: &str) -> (String, Option<String>) {
    if line.trim_start().starts_with('{')
        && let Ok(value) = serde_json::from_str::<Value>(line)
    {
        let fields = value.get("fields");
        let message = fields
            .and_then(|f| f.get("message"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let path = fields
            .and_then(|f| f.get("path"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return (message, path);
    }
    let path = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("path="))
        .map(|p| p.trim_matches('"').to_owned());
    (line.to_owned(), path)
}

/// A size written as "<number> <unit>" at the start of `text`.
fn leading_size(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    let number: f64 = words.next()?.trim_matches(['(', ',']).parse().ok()?;
    let unit = words.next()?.trim_matches([',', ')', ';', ':']);
    let factor = match unit {
        "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => MIB as f64,
        "GiB" => GIB as f64,
        "TiB" => (GIB as f64) * 1024.0,
        _ => return None,
    };
    Some((number * factor) as u64)
}

fn size_after(text: &str, marker: &str) -> Option<u64> {
    let start = text.find(marker)? + marker.len();
    leading_size(&text[start..])
}

/// The size that ends just before `marker`, as in "190.9 MiB of VRAM".
fn size_before(text: &str, marker: &str) -> Option<u64> {
    let end = text.find(marker)?;
    let words: Vec<&str> = text[..end].split_whitespace().collect();
    let n = words.len();
    if n < 2 {
        return None;
    }
    leading_size(&format!("{} {}", words[n - 2], words[n - 1]))
}

fn number_after(text: &str, marker: &str) -> Option<u64> {
    let start = text.find(marker)? + marker.len();
    text[start..]
        .split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())?
        .parse()
        .ok()
}

fn number_before(text: &str, marker: &str) -> Option<u64> {
    let end = text.find(marker)?;
    text[..end].split_whitespace().last()?.parse().ok()
}

/// The event of the line that ends a load (`event = "model_loaded"`, also
/// `event=model_loaded` in text logs). Its message was "loaded in N s" until
/// Ares 31ab584 made it "weights on the devices and the engine started in
/// N s"; the event stayed.
const MODEL_LOADED: &str = "model_loaded";

/// Follows Ares' log through a load and returns the measurement when the
/// device's final account ("…; taken X GiB, free Y MiB") arrives.
#[derive(Default)]
pub struct LoadRecorder {
    pending: Option<MeasuredLoad>,
    /// A load whose device has given its account and that waits for the
    /// ledger's line after it, for the DFlash drafter's reservations.
    awaiting_ledger: Option<MeasuredLoad>,
    /// The mixture loaded last: Ares says which slots it made after it says
    /// that the model is loaded.
    mixture: Option<MeasuredLoad>,
}

impl LoadRecorder {
    pub fn observe(&mut self, line: &str) -> Option<MeasuredLoad> {
        // Most log lines are about requests; skip them before parsing JSON.
        let relevant = [
            "GiB",
            "MiB",
            "opened the model",
            "plan: ",
            "loaded in ",
            MODEL_LOADED,
            "steps of up to ",
        ];
        if !relevant.iter().any(|word| line.contains(word)) {
            return None;
        }
        let (message, path) = message_of(line);
        let m = message.as_str();
        if let Some(mut load) = self.awaiting_ledger.take() {
            // "device 0: the ledger holds 13.43 GiB in 40 reservations: weights
            // …; dflash drafter: weights 868.7 MiB; dflash drafter: keys and
            // values of the last window 40.3 MiB; dflash drafter: scratch 145.5
            // MiB; dflash drafter: step records 421.2 KiB; …", right after the
            // device's account. Any other line ends the wait without it.
            if m.starts_with("device ") && m.contains("the ledger holds ") {
                load.dflash_ledger =
                    size_after(m, "dflash drafter: weights ").map(|weights| DflashBytes {
                        weights,
                        ring: size_after(m, "dflash drafter: keys and values of the last window ")
                            .unwrap_or(0),
                        scratch: size_after(m, "dflash drafter: scratch ").unwrap_or(0),
                        records: size_after(m, "dflash drafter: step records ").unwrap_or(0),
                    });
                return Some(load);
            }
            if !m.starts_with("opened the model file") {
                return Some(load);
            }
            // A new load begins: the waiting one is done, the new one is noted.
            let done = Some(load);
            self.observe(line);
            return done;
        }
        if m.starts_with("opened the model file") {
            let path = path?;
            let file_bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            self.mixture = None;
            self.pending = Some(MeasuredLoad {
                model_path: path,
                file_bytes,
                ..Default::default()
            });
            return None;
        }
        if m.starts_with("device ") && m.contains(" slots for experts in ") {
            // "device 0 (…): Whole of layers 0..40, dense weights …, 8480 slots
            // for experts in 9.69 GiB, …; taken …": a mixture's account.
            let slots = number_before(m, " slots for experts in ");
            let bytes = size_after(m, " slots for experts in ");
            let pending = self.pending.is_some();
            let load = self.pending.as_mut().or(self.mixture.as_mut())?;
            load.moe_slots = slots;
            load.moe_slot_bytes = bytes;
            return (!pending).then(|| load.clone());
        }
        let load = self.pending.as_mut()?;
        if m.starts_with("device ") && m.contains("a plan may take") && load.plan_may_take.is_none()
        {
            load.device_name = m
                .split(':')
                .nth(1)
                .and_then(|rest| rest.split(',').next())
                .map(|name| name.trim().to_owned());
            // "… 14.30 GiB of 15.62 GiB free, …": the total is the size before " free".
            load.cuda_total = size_before(m, " free");
            load.engine_held = size_before(m, " there already");
            load.plan_may_take = size_after(m, "a plan may take ");
        } else if m.starts_with("plan: context of ") {
            load.context = number_after(m, "plan: context of ");
            load.parallel = number_before(m, " sequence at once")
                .or_else(|| number_before(m, " sequences at once"));
            // A mixture says where its K and V lie: "K and V of the first N
            // tokens in VRAM" before Ares #201, "K and V in page-locked RAM"
            // (page 0 alone in VRAM) after it.
            load.kv_near_tokens = number_after(m, "K and V of the first ").or_else(|| {
                m.contains("K and V in page-locked RAM")
                    .then_some(MOE_NEAR_TOKENS)
            });
        } else if let Some(rest) = m.strip_prefix("plan: K in ") {
            let k = rest.split([',', ';']).next().map(str::trim);
            let v = m
                .find(" V in ")
                .and_then(|i| m[i + 6..].split([',', ';']).next())
                .map(str::trim);
            if let (Some(k), Some(v)) = (k, v) {
                load.kv = Some((k.to_owned(), v.to_owned()));
            }
            // "the indexer's pooled keys in f16" (Ares 31ab584 on).
            load.keys = m
                .find("pooled keys in ")
                .and_then(|i| m[i + 15..].split([',', ';']).next())
                .map(|keys| keys.trim().to_owned());
            // "no speculation: the model drafts with its MTP block (--drafters
            // mtp)" names the block without drafting.
            load.mtp = Some(m.contains("MTP block") && !m.contains("no speculation"));
            // "a vocabulary of N tokens", or "the N tokens whose head rows are
            // there" (Ares b1d142c5): the rows of the head it drafts from.
            load.draft_rows = number_after(m, "a vocabulary of ")
                .or_else(|| number_before(m, " tokens whose head rows"));
            load.dflash = m.contains("the DFlash drafter") && !m.contains("no speculation");
            load.window = number_after(m, "windows of up to ");
        } else if m.starts_with("images:") {
            load.images = size_before(m, " of VRAM");
            load.ram_projector = size_before(m, " of page-locked RAM");
            load.image_rows = number_after(m, " to ").filter(|_| m.contains("images of"));
            load.projector_in_vram = Some(!m.contains("its weights in RAM"));
        } else if m.starts_with("plan: RAM") {
            load.ram_step_buffers = size_before(m, " for its step buffers");
            load.ram_embedding = size_before(m, " for the token embedding table");
            load.ram_transit = size_before(m, " for checkpoints in transit");
        } else if m.starts_with("estimate, device ") && !m.contains("room for expert slots ") {
            // A dense model's plan: "with this plan 13.68 GiB of the 13.93 GiB".
            load.planned = size_after(m, "with this plan ");
        } else if m.starts_with("estimate, device ") {
            // Flash-Next logs its plan, not what it took.
            load.weights = size_after(m, "dense weights ");
            load.kv_per_1000 = size_before(m, " per 1000 tokens");
            load.moe_slot_room = size_after(m, "room for expert slots ");
        } else if m.starts_with("steps of up to ") {
            load.moe_ubatch = number_after(m, "steps of up to ");
        } else if (m.starts_with("loaded in ") || line.contains(MODEL_LOADED))
            && load.moe_slot_room.is_some()
        {
            load.measured_at = now_secs();
            self.mixture = self.pending.take();
            return self.mixture.clone();
        } else if m.starts_with("device ") && m.contains("; taken ") {
            load.weights = size_after(m, "): weights ");
            // "recurrent state 149.6 MiB (149.6 MiB per sequence)", or since Ares
            // b85c4346 "state 54.4 MiB (54.4 MiB per sequence, of which …)".
            load.recurrent_per_sequence = size_before(m, " per sequence");
            load.kv_per_1000 = size_before(m, " per 1000 tokens)");
            load.taken = size_after(m, "; taken ");
            load.measured_at = now_secs();
            let done = self.pending.take()?;
            if !done.complete() {
                return None;
            }
            if done.dflash {
                self.awaiting_ledger = Some(done);
                return None;
            }
            return Some(done);
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Hardware

#[derive(Debug, Clone, Serialize)]
pub struct GpuReading {
    pub index: u32,
    pub name: String,
    pub total: u64,
    /// Memory the driver keeps for itself; CUDA sees the total without it.
    pub reserved: u64,
    /// Memory in use, the reserved part not included (total = reserved +
    /// used + free).
    pub used: u64,
    pub display_active: bool,
    /// What the running Ares process holds on this GPU.
    pub ares_used: u64,
}

/// The last nvidia-smi reading, when it was taken and for which Ares
/// process (its `ares_used` is that process' share).
type GpuCache = Option<(Instant, Option<u32>, Result<Vec<GpuReading>, String>)>;
static GPUS: Mutex<GpuCache> = Mutex::new(None);

/// GPU memory from nvidia-smi, cached for three seconds. Blocking.
pub fn read_gpus(ares_pid: Option<u32>) -> Result<Vec<GpuReading>, String> {
    if let Some((at, pid, result)) = GPUS.lock().unwrap().as_ref()
        && at.elapsed() < Duration::from_secs(3)
        && *pid == ares_pid
    {
        return result.clone();
    }
    let result = query_gpus(ares_pid);
    *GPUS.lock().unwrap() = Some((Instant::now(), ares_pid, result.clone()));
    result
}

fn query_gpus(ares_pid: Option<u32>) -> Result<Vec<GpuReading>, String> {
    let run = |args: &[&str]| -> Result<String, String> {
        let output = std::process::Command::new("nvidia-smi")
            .args(args)
            .output()
            .map_err(|e| format!("nvidia-smi: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let gpus = run(&[
        "--query-gpu=index,uuid,name,memory.total,memory.reserved,memory.used,display_active",
        "--format=csv,noheader,nounits",
    ])?;
    let apps = run(&[
        "--query-compute-apps=gpu_uuid,pid,used_memory",
        "--format=csv,noheader,nounits",
    ])
    .unwrap_or_default();
    let mib = |s: &str| s.trim().parse::<u64>().unwrap_or(0) * MIB;
    let mut out = Vec::new();
    for line in gpus.lines() {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        if f.len() < 7 {
            continue;
        }
        let ares_used = apps
            .lines()
            .map(|l| l.split(',').map(str::trim).collect::<Vec<_>>())
            .filter(|a| a.len() >= 3 && a[0] == f[1])
            .filter(|a| ares_pid.is_some_and(|pid| a[1].parse::<u32>().ok() == Some(pid)))
            .map(|a| mib(a[2]))
            .sum();
        out.push(GpuReading {
            index: f[0].parse().unwrap_or(0),
            name: f[2].to_owned(),
            total: mib(f[3]),
            reserved: mib(f[4]),
            used: mib(f[5]),
            display_active: f[6].eq_ignore_ascii_case("enabled"),
            ares_used,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Default)]
pub struct Host {
    pub ram_total: u64,
    pub ram_available: u64,
    /// RAM the running Ares process holds; available again when it reloads.
    pub ares_ram: u64,
    /// The kernel's reserve: the high watermarks of its zones.
    pub kernel_reserve: u64,
}

/// Host RAM now, and what the running Ares holds of it. Blocking.
pub fn read_host(ares_pid: Option<u32>) -> Host {
    let Ok(mut sys) = sysinfo::System::new() else {
        return Host::default();
    };
    sys.refresh_memory();
    let mut host = Host {
        ram_total: sys.total_memory(),
        ram_available: sys.available_memory(),
        ares_ram: 0,
        kernel_reserve: kernel_reserve().unwrap_or(128 * MIB),
    };
    if let Some(pid) = ares_pid {
        host.ares_ram = process_own_ram(pid).unwrap_or_else(|| {
            let pid = sysinfo::Pid::from_u32(pid);
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
            sys.process(pid).map(|p| p.memory()).unwrap_or(0)
        });
    }
    host
}

/// The high watermarks of the kernel's memory zones, as Ares reads them.
fn kernel_reserve() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/zoneinfo").ok()?;
    let pages: u64 = text
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("high "))
        .filter_map(|p| p.trim().parse::<u64>().ok())
        .sum();
    (pages > 0).then_some(pages * 4096)
}

/// The RAM a process holds that only it can free: its own pages and the
/// page-locked buffers (`RssAnon` + `RssShmem`). The model file's pages it
/// maps (`RssFile`) are page cache, which the machine already counts as
/// available, so adding them would count them twice.
fn process_own_ram(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kib = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|rest| {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
    };
    Some((kib("RssAnon:")? + kib("RssShmem:").unwrap_or(0)) * 1024)
}

/// Feeds Ares' log to a [`LoadRecorder`] and keeps every complete
/// measurement. Runs for the life of the process.
pub fn spawn_recorder(
    profiles: Arc<Profiles>,
    mut logs: tokio::sync::broadcast::Receiver<crate::supervisor::LogLine>,
) {
    tokio::spawn(async move {
        let mut recorder = LoadRecorder::default();
        loop {
            match logs.recv().await {
                Ok(entry) if entry.stream != "easy-ares" => {
                    if let Some(load) = recorder.observe(&entry.line) {
                        tracing::info!("recorded the memory Ares measured for {}", load.model_path);
                        profiles.note_read(load.missing_lines());
                        profiles.record(load);
                    }
                }
                Ok(_) => {}
                // Lines were dropped: a load missing now says nothing about
                // the wording.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    profiles.note_read(Vec::new());
                }
                Err(_) => break,
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The estimate

#[derive(Debug, Clone, Serialize)]
pub struct Segment {
    pub key: &'static str,
    pub label: &'static str,
    pub bytes: u64,
    pub detail: String,
    /// Takes whatever is left, like the prompt cache in RAM.
    pub elastic: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pool {
    pub budget: Option<u64>,
    pub budget_detail: String,
    pub segments: Vec<Segment>,
    pub used: u64,
    pub spare: Option<i64>,
    pub status: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextInfo {
    pub requested: Option<u64>,
    pub used: u64,
    pub chosen_by_ares: bool,
    pub max_fit: Option<u64>,
    pub trained: u64,
    pub per_1000_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Estimate {
    /// measured, estimated, rough, unsupported or unavailable.
    pub source: &'static str,
    pub basis: String,
    pub status: &'static str,
    pub headline: String,
    pub model: Option<Value>,
    pub vram: Option<Pool>,
    pub ram: Option<Pool>,
    /// Mixtures of experts: where the experts and the n-gram table end up.
    pub experts: Option<ExpertPlacement>,
    pub context: Option<ContextInfo>,
    pub suggestions: Vec<String>,
    pub notes: Vec<String>,
    /// A dense model's DFlash drafter file: the form Ares loads it in by
    /// this estimate (`asis`, `q4`, `q2`, or `without` when no form fits).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dflash_form: Option<DraftForm>,
    /// The most context each form of that drafter leaves room for, past the
    /// model's own if the card holds more: the drafter as it is first and
    /// the smallest form last.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dflash_max_fit: Vec<(DraftForm, u64)>,
}

/// Where Flash-Next's experts go: VRAM slots first, the RAM tier next, and
/// the rest is read from the model file on the SSD while the model runs.
#[derive(Debug, Clone, Serialize)]
pub struct ExpertPlacement {
    pub total: u64,
    pub in_vram: u64,
    pub in_ram: u64,
    pub on_ssd: u64,
    /// One expert of one layer.
    pub expert_bytes: u64,
    pub count: u64,
    pub used_per_token: u64,
    pub layers: u64,
    /// The n-gram embedding table, read from the SSD row by row.
    pub ngram_table: u64,
    /// The context's K and V: in VRAM (first pages) and in RAM (the rest).
    pub context_in_vram: u64,
    pub context_in_ram: u64,
}

impl Estimate {
    pub fn failed(error: &str) -> Self {
        Self::unavailable(format!("The estimate failed: {error}"))
    }

    fn unavailable(headline: impl Into<String>) -> Self {
        Estimate {
            source: "unavailable",
            basis: String::new(),
            status: "unknown",
            headline: headline.into(),
            model: None,
            vram: None,
            ram: None,
            experts: None,
            context: None,
            suggestions: Vec::new(),
            notes: Vec::new(),
            dflash_form: None,
            dflash_max_fit: Vec::new(),
        }
    }
}

/// Everything an estimate needs besides the configuration.
pub struct Environment<'a> {
    pub gpus: Result<Vec<GpuReading>, String>,
    pub host: Host,
    pub measured: Option<MeasuredLoad>,
    /// GPU indexes from the configuration's `devices`, empty for all.
    pub devices: Vec<u32>,
    /// The VRAM cap that would apply: an exclusive cap or the server's.
    pub vram_cap: Option<&'a str>,
    /// Where the cap is set, for the budget text: "Settings" or "this
    /// configuration's exclusive VRAM limit".
    pub cap_source: &'a str,
    pub server_ram_limit: Option<u64>,
    /// The Ares build has a default context of its own for some models
    /// (`Capabilities::default_contexts`).
    pub default_contexts: bool,
}

pub fn gib(bytes: u64) -> String {
    let value = bytes as f64 / GIB as f64;
    if value >= 10.0 {
        format!("{value:.1} GiB")
    } else if value >= 1.0 {
        format!("{value:.2} GiB")
    } else {
        format!("{:.0} MiB", bytes as f64 / MIB as f64)
    }
}

fn tokens(n: u64) -> String {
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

/// Per-device VRAM caps: "10G" for every device or "0:10G,1:11G".
fn cap_for(cap: Option<&str>, index: u32) -> Option<u64> {
    let cap = cap?.trim();
    if cap.is_empty() {
        return None;
    }
    if cap.contains(':') {
        cap.split(',').find_map(|part| {
            let (i, size) = part.split_once(':')?;
            (i.trim().parse::<u32>().ok()? == index)
                .then(|| parse_size(size))
                .flatten()
        })
    } else {
        parse_size(cap)
    }
}

/// What Ares may plan on the chosen GPUs, by its own rules (Ares
/// docs/user/hardware.md#vram): free memory less a reserve, or a cap.
fn vram_budget(env: &Environment) -> Result<(u64, String), String> {
    let gpus = env.gpus.as_ref().map_err(|e| e.clone())?;
    let chosen: Vec<&GpuReading> = gpus
        .iter()
        .filter(|g| env.devices.is_empty() || env.devices.contains(&g.index))
        .collect();
    if chosen.is_empty() {
        return Err("no NVIDIA GPU found".into());
    }
    let held = env
        .measured
        .as_ref()
        .and_then(|m| m.engine_held)
        .unwrap_or(ENGINE_HELD);
    let mut plan = 0u64;
    let mut parts = Vec::new();
    for gpu in &chosen {
        let usable_total = gpu.total.saturating_sub(gpu.reserved);
        // nvidia-smi's `used` leaves the reserved part out already.
        let others = gpu.used.saturating_sub(gpu.ares_used);
        let free = usable_total.saturating_sub(others).saturating_sub(held);
        let device_plan = match cap_for(env.vram_cap, gpu.index) {
            Some(cap) => {
                let capped = cap.saturating_sub(held);
                parts.push(if free < capped {
                    format!(
                        "{}: the {} VRAM limit from {}, but other programs use {}, which leaves {}",
                        gpu.name,
                        gib(cap),
                        env.cap_source,
                        gib(others),
                        gib(free)
                    )
                } else {
                    format!(
                        "{}: the {} VRAM limit from {}, less {} the engine holds",
                        gpu.name,
                        gib(cap),
                        env.cap_source,
                        gib(held)
                    )
                });
                free.min(capped)
            }
            None => {
                let sixteenth = gpu.total / 16;
                let display = if gpu.display_active { sixteenth } else { 0 };
                let for_others = others.min(sixteenth);
                parts.push(format!(
                    "{}: {} free, {} used by other programs{}",
                    gpu.name,
                    gib(free),
                    gib(others),
                    if gpu.display_active {
                        ", a reserve for the display"
                    } else {
                        ""
                    }
                ));
                free.saturating_sub(display + for_others)
            }
        };
        plan += device_plan.saturating_sub(UNRESERVED);
    }
    Ok((
        plan,
        format!(
            "{}, and the {} Ares keeps free",
            parts.join("; "),
            gib(UNRESERVED)
        ),
    ))
}

pub fn estimate(
    model: Option<&Path>,
    options: &BTreeMap<String, Value>,
    base: Option<&Path>,
    env: &Environment,
) -> Estimate {
    let Some(model) = model else {
        return Estimate::unavailable("Choose a model file to see how much memory it needs.");
    };
    let facts = match model_facts(model) {
        Ok(facts) => facts,
        Err(error) => return Estimate::unavailable(format!("Cannot read the model file: {error}")),
    };
    estimate_facts(model, &facts, options, base, env)
}

/// The estimate for a model whose facts are already known (or made up, in
/// tests). `model` is only used to match a measured load.
pub fn estimate_facts(
    model: &Path,
    facts: &ModelFacts,
    options: &BTreeMap<String, Value>,
    base: Option<&Path>,
    env: &Environment,
) -> Estimate {
    let model_info = serde_json::json!({
        "name": facts.name,
        "architecture": facts.architecture,
        "file_bytes": facts.tensor_bytes,
        "trained_context": facts.trained_context,
    });
    if !facts.supported() {
        let mut e = Estimate::unavailable(format!(
            "Ares does not run the {} architecture (it runs {}), so it would refuse this model.",
            if facts.architecture.is_empty() {
                "unknown"
            } else {
                &facts.architecture
            },
            crate::companions::architectures_text()
        ));
        e.source = "unsupported";
        e.status = "over";
        e.model = Some(model_info);
        return e;
    }

    let mut notes = Vec::new();
    let inputs = Inputs::from_options(options, facts, base, &mut notes);
    let parts = formula(facts, &inputs);
    let measured = env.measured.as_ref().filter(|m| {
        m.model_path == model.to_string_lossy()
            && file_stamp(model).map(|s| s.0) == Some(m.file_bytes)
    });
    // The context Ares wants when none is named.
    let wished = if env.default_contexts {
        facts.default_context(number_option(options, "parallel"))
    } else {
        facts.trained_context
    }
    .max(1);
    if facts.moe() {
        return estimate_moe(
            model_info, facts, &inputs, &parts, env, measured, wished, notes,
        );
    }
    let calibration = measured.and_then(|m| calibrate(facts, m, inputs.dflash.as_ref()));
    let (source, basis) = match (&calibration, measured) {
        (Some(_), Some(m)) => (
            "measured",
            format!(
                "Calibrated by what Ares measured when it loaded this file{}.",
                if m.measured_at > 0 {
                    format!(" ({})", ago(m.measured_at))
                } else {
                    String::new()
                }
            ),
        ),
        _ => (
            "estimated",
            "Estimated from the model file. It becomes exact once Ares has loaded this file with Easy-Ares.".to_owned(),
        ),
    };
    // The parts with `inputs`, calibrated by the measured load.
    let parts_of = |inputs: &Inputs| {
        let parts = formula(facts, inputs);
        match &calibration {
            Some(c) => {
                let mut parts = apply(parts, c);
                if inputs.dflash.is_some() {
                    parts.drafter = (parts.drafter + c.drafter).max(0.0);
                }
                parts
            }
            None => parts,
        }
    };
    let fixed_of = |parts: &Parts, inputs: &Inputs| {
        parts.weights
            + parts.drafter
            + parts.buffers
            + parts.images
            + parts.recurrent * inputs.parallel as f64
    };
    // Ares judges the fit by its own plan, a little above what it then
    // takes: by as much as it did when it loaded this file, else by what it
    // usually does; and by what the plan counts for a DFlash drafter beyond
    // its reservations.
    let plan_margin = |inputs: &Inputs| match calibration.as_ref().and_then(|c| c.margin) {
        Some(margin) => (margin + window_plan_extra(facts, inputs)).max(0.0) as u64,
        None => PLAN_MARGIN,
    } + inputs.dflash_plan_extra();
    let plan = vram_budget(env);

    // A DFlash drafter that does not fit as it is, Ares loads in the larger
    // of the forms it writes of it in four and two bits that fits, else the
    // model without it (Ares `load/drafters.rs`, `decide`): a form fits when
    // the plan leaves the context named, or without one a page more than a
    // page a sequence.
    let mut dflash_form = inputs.dflash.as_ref().map(|_| inputs.dflash_form);
    let mut dflash_max_fit = Vec::new();
    let mut inputs = inputs;
    if let (Some(shape), Ok((plan, _))) = (inputs.dflash.clone(), &plan) {
        // The VRAM the plan leaves for the context with the drafter in a form,
        // and the tokens it holds.
        let room = |inputs: &Inputs| {
            let parts = parts_of(inputs);
            let usable = plan.saturating_sub(plan_margin(inputs)) as f64;
            (usable - fixed_of(&parts, inputs), parts.kv_per_token)
        };
        let fits = |inputs: &Inputs| {
            let (room, per_token) = room(inputs);
            let tokens = inputs
                .context
                .unwrap_or(CELLS_PER_PAGE * (inputs.parallel + 1));
            room >= per_token * tokens as f64
        };
        dflash_max_fit = std::iter::once(DraftForm::AsIs)
            .chain(shape.fallbacks())
            .map(|form| {
                let (room, per_token) = room(&inputs.with_dflash_form(form));
                let tokens = if per_token > 0.0 {
                    (room.max(0.0) / per_token) as u64
                } else {
                    facts.trained_context
                };
                (form, tokens / 1024 * 1024)
            })
            .collect();
        let form = std::iter::once(DraftForm::AsIs)
            .chain(shape.fallbacks())
            .find(|form| fits(&inputs.with_dflash_form(*form)))
            .unwrap_or(DraftForm::Without);
        let room_for = if inputs.context.is_some() {
            "beside the model and its context"
        } else {
            "beside the model"
        };
        match form {
            DraftForm::AsIs => {}
            DraftForm::Without => notes.push(format!(
                "The DFlash drafter does not fit {room_for}, as it is ({}) nor in the smaller forms Ares writes of it: Ares loads the model without it.",
                gib(shape.as_is)
            )),
            smaller => notes.push(format!(
                "The DFlash drafter as it is ({}) does not fit {room_for}: Ares loads it {} ({}), a form it writes of the file and quantizes to fit. The first load with these settings writes the smaller forms and tries the larger ones first, which takes a minute or so longer.",
                gib(shape.as_is),
                smaller.title(),
                gib(shape.weights(smaller))
            )),
        }
        inputs = inputs.with_dflash_form(form);
        dflash_form = Some(form);
    }
    let parts = parts_of(&inputs);
    let fixed = fixed_of(&parts, &inputs);
    let margin = plan_margin(&inputs);
    let budget = plan.map(|(u, detail)| {
        (
            u.saturating_sub(margin),
            format!(
                "{detail}, less {} by which Ares' own plan exceeds what it then takes",
                gib(margin)
            ),
        )
    });
    let trained = facts.trained_context.max(1);
    let max_fit = budget.as_ref().ok().map(|(usable, _)| {
        let room = (*usable as f64 - fixed).max(0.0);
        let fit = if parts.kv_per_token > 0.0 {
            (room / parts.kv_per_token) as u64
        } else {
            trained
        };
        (fit.min(trained) / 1024) * 1024
    });
    let (context, chosen_by_ares) = match inputs.context {
        Some(c) => (c, false),
        // Without a context Ares takes the model's own or its default for the
        // model, as far as free VRAM holds it.
        None => (
            max_fit.unwrap_or(trained.min(8192)).min(wished).max(1024),
            true,
        ),
    };
    let kv_bytes = parts.kv_per_token * context as f64;

    let mut segments = vec![
        Segment {
            key: "weights",
            label: "Model weights",
            bytes: parts.weights as u64,
            detail: "every layer of the model".into(),
            elastic: false,
        },
        Segment {
            key: "context",
            label: "Context (K/V cache)",
            bytes: kv_bytes as u64,
            detail: format!(
                "{} tokens at {} per 1000 ({}{})",
                tokens(context),
                gib((parts.kv_per_token * 1000.0) as u64),
                inputs.kv.0,
                if inputs.kv.0 == inputs.kv.1 {
                    String::new()
                } else {
                    format!(",{}", inputs.kv.1)
                }
            ),
            elastic: false,
        },
        Segment {
            key: "state",
            label: "Per-request state",
            bytes: (parts.recurrent * inputs.parallel as f64) as u64,
            detail: format!(
                "{} parallel × {} of {}",
                inputs.parallel,
                gib(parts.recurrent as u64),
                state_name(facts)
            ),
            elastic: false,
        },
        Segment {
            key: "drafter",
            label: "Drafter",
            bytes: parts.drafter as u64,
            detail: if inputs.dflash.is_some() {
                let b = inputs.dflash_bytes();
                format!(
                    "{}the DFlash drafter {}: weights {}, K and V of its last window {}, scratch {}",
                    if inputs.mtp { "the MTP block and " } else { "" },
                    match inputs.dflash_form {
                        DraftForm::AsIs => "as it is".to_owned(),
                        form => format!(
                            "{}, which Ares quantizes it to so that it fits",
                            form.title()
                        ),
                    },
                    gib(b.weights),
                    gib(b.ring),
                    gib(b.scratch + b.records)
                )
            } else if inputs.model_drafter {
                format!(
                    "{}{} vocabulary rows on the GPU",
                    if inputs.mtp {
                        "the MTP block and "
                    } else {
                        "drafter files and "
                    },
                    tokens(inputs.draft_rows)
                )
            } else {
                "no model drafter".into()
            },
            elastic: false,
        },
        Segment {
            key: "images",
            label: "Images",
            bytes: parts.images as u64,
            detail: if inputs.projector_bytes == 0 {
                "no image projector".into()
            } else if inputs.projector_in_vram {
                format!(
                    "projector weights and scratch for {} tokens per image",
                    tokens(inputs.image_max_tokens)
                )
            } else {
                format!(
                    "tower scratch for {} tokens per image",
                    tokens(inputs.image_max_tokens)
                )
            },
            elastic: false,
        },
        Segment {
            key: "buffers",
            label: "Working buffers",
            bytes: parts.buffers as u64,
            detail: format!("step scratch for {} rows and small buffers", inputs.ubatch),
            elastic: false,
        },
    ];
    segments.retain(|s| s.bytes > 0);
    let used: u64 = segments.iter().map(|s| s.bytes).sum();

    let mut suggestions = Vec::new();
    let (vram, status, headline) = match &budget {
        Ok((usable, detail)) => {
            let spare = *usable as i64 - used as i64;
            let status = if spare < 0 {
                "over"
            } else if (spare as u64) < TIGHT {
                "tight"
            } else {
                "fits"
            };
            let headline = match status {
                "over" => format!(
                    "Won't load: needs {} more VRAM than the {} Ares may use.",
                    gib((-spare) as u64),
                    gib(*usable)
                ),
                "tight" => format!("Fits, but only {} of VRAM to spare.", gib(spare as u64)),
                _ => format!("Fits, with {} of VRAM to spare.", gib(spare as u64)),
            };
            if status == "over" {
                if let Some(fit) = max_fit.filter(|f| *f >= 1024) {
                    suggestions.push(format!(
                        "Lower the context to {} tokens or less.",
                        tokens(fit)
                    ));
                } else {
                    suggestions.push(
                        "The model does not fit even without context: choose a smaller quantization or another GPU.".into(),
                    );
                }
                // A sliding model's ring goes with a tiled format: fewer bits
                // would cost more.
                if inputs.kv.0 != "q4" && facts.sliding_layers == 0 {
                    suggestions
                        .push("Store the context in fewer bits (a lower K/V format).".into());
                }
                if inputs.parallel > 1 {
                    suggestions.push(format!(
                        "Run fewer parallel requests ({} each needs {}).",
                        inputs.parallel,
                        gib(parts.recurrent as u64)
                    ));
                }
                if inputs.projector_in_vram {
                    suggestions.push("Keep the image projector in RAM.".into());
                }
            }
            (
                Some(Pool {
                    budget: Some(*usable),
                    budget_detail: detail.clone(),
                    used,
                    spare: Some(spare),
                    status,
                    segments,
                }),
                status,
                headline,
            )
        }
        Err(error) => {
            notes.push(format!(
                "No GPU reading ({error}), so fit cannot be checked."
            ));
            (
                Some(Pool {
                    budget: None,
                    budget_detail: error.clone(),
                    used,
                    spare: None,
                    status: "unknown",
                    segments,
                }),
                "unknown",
                format!("Needs about {} of VRAM.", gib(used)),
            )
        }
    };
    if chosen_by_ares {
        notes.push(format!(
            "No context set: Ares fills the free VRAM, about {} tokens here.",
            tokens(context)
        ));
    }
    if inputs.context.is_some_and(|c| c > trained) {
        notes.push(format!(
            "The model was trained for {} tokens; one request holds at most that.",
            tokens(trained)
        ));
    }

    let ram = ram_pool(facts, &inputs, &parts, env, measured);
    let status = if ram.status == "over" { "over" } else { status };
    let headline = if ram.status == "over" {
        format!("Won't load: {}", ram.budget_detail)
    } else {
        headline
    };

    Estimate {
        source,
        basis,
        status,
        headline,
        model: Some(model_info),
        vram,
        ram: Some(ram),
        experts: None,
        context: Some(ContextInfo {
            requested: inputs.context,
            used: context,
            chosen_by_ares,
            max_fit,
            trained,
            per_1000_tokens: (parts.kv_per_token * 1000.0) as u64,
        }),
        suggestions,
        notes,
        dflash_form,
        dflash_max_fit,
    }
}

fn ram_pool(
    facts: &ModelFacts,
    inputs: &Inputs,
    parts: &Parts,
    env: &Environment,
    measured: Option<&MeasuredLoad>,
) -> Pool {
    let m = |f: fn(&MeasuredLoad) -> Option<u64>| measured.and_then(f);
    let mut segments = Vec::new();
    if facts.token_embd_bytes > 0 {
        segments.push(Segment {
            key: "embedding",
            label: "Token table",
            bytes: m(|l| l.ram_embedding).unwrap_or(facts.token_embd_bytes + MIB),
            detail: "the token embedding table, locked in RAM".into(),
            elastic: false,
        });
    }
    if inputs.projector_bytes > 0 && !inputs.projector_in_vram {
        segments.push(Segment {
            key: "projector",
            label: "Image projector",
            bytes: m(|l| l.ram_projector).unwrap_or(inputs.projector_bytes),
            detail: "projector weights, uploaded for each new image".into(),
            elastic: false,
        });
    }
    if inputs.cache {
        segments.push(Segment {
            key: "transit",
            label: "Cache transfers",
            bytes: m(|l| l.ram_transit).unwrap_or((parts.recurrent * 3.0) as u64),
            detail: "checkpoints on their way to the prompt cache on disk".into(),
            elastic: false,
        });
    }
    segments.push(Segment {
        key: "buffers",
        label: "Step buffers",
        bytes: m(|l| l.ram_step_buffers).unwrap_or(11 * MIB),
        detail: "host-side buffers of a step".into(),
        elastic: false,
    });
    let (budget, mut detail) = ram_budget(inputs, env);
    let used_fixed: u64 = segments.iter().map(|s| s.bytes).sum();
    let (status, spare) = match budget {
        Some(b) if used_fixed > b => ("over", Some(b as i64 - used_fixed as i64)),
        Some(b) => {
            let rest = b - used_fixed;
            segments.push(prompt_cache_segment(rest));
            ("fits", Some(rest as i64))
        }
        None => ("unknown", None),
    };
    if status == "over" {
        detail = format!(
            "it needs {} of RAM to run, more than {}.",
            gib(used_fixed),
            detail
        );
    }
    Pool {
        budget,
        budget_detail: detail,
        used: used_fixed,
        spare,
        status,
        segments,
    }
}

/// What a configuration may use of RAM, and the sentence that says why.
fn ram_budget(inputs: &Inputs, env: &Environment) -> (Option<u64>, String) {
    let machine = env.host.ram_available + env.host.ares_ram;
    let limit = inputs.ram_limit.or(env.server_ram_limit);
    let headroom = ram_headroom(&env.host);
    let budget = if machine > 0 {
        Some(match limit {
            Some(limit) => limit.min(machine.saturating_sub(headroom)),
            None => machine.saturating_sub(headroom),
        })
    } else {
        limit
    };
    let mut detail = match (inputs.ram_limit, env.server_ram_limit) {
        (Some(l), _) => format!("this configuration's RAM budget of {}", gib(l)),
        (None, Some(l)) => format!("the server's RAM limit of {}", gib(l)),
        _ => "the RAM the machine has free".into(),
    };
    if let (Some(l), true) = (limit, machine > 0)
        && l > machine
    {
        detail.push_str(&format!(", but only {} is free now", gib(machine)));
    }
    (budget, detail)
}

fn prompt_cache_segment(bytes: u64) -> Segment {
    Segment {
        key: "prompt_cache",
        label: "Prompt cache",
        bytes,
        detail: "reused conversations; takes what is left and gives it back when other programs need RAM".into(),
        elastic: true,
    }
}

fn percent(part: u64, whole: u64) -> u64 {
    if whole == 0 {
        0
    } else {
        ((part as f64 / whole as f64) * 100.0).round() as u64
    }
}

/// Flash-Next by Ares' placement rules (Ares
/// `docs/dev/architecture/flash-next.md`, `docs/user/hardware.md`): the dense
/// part, the drafter, the indexer keys of every page and the K and V of page
/// 0 stay on the GPU, and what the GPU has left is slots for experts. The
/// other pages' K and V are booked in RAM, the experts without a
/// VRAM slot fill the RAM tier, and the remainder is read from the model file
/// on the SSD while the model runs. The n-gram table is read from the SSD
/// row by row and is neither in VRAM nor in RAM.
#[allow(clippy::too_many_arguments)]
fn estimate_moe(
    model_info: Value,
    facts: &ModelFacts,
    inputs: &Inputs,
    parts: &Parts,
    env: &Environment,
    measured: Option<&MeasuredLoad>,
    wished: u64,
    mut notes: Vec<String>,
) -> Estimate {
    let trained = facts.trained_context.max(1);
    let state = parts.recurrent * inputs.parallel as f64;
    let expert_size = facts.expert_size();
    let slot_size = facts.expert_size();
    // The plan's own overhead, measured on Flash-Next, scaled like its step
    // buffers.
    let overhead = MOE_SLOT_OVERHEAD * facts.step_scale();
    // Each layer keeps at least a row's picks in VRAM, and a tenth more for
    // the rounding of slots (Ares `slot_floors`, with the CPU serving what
    // VRAM cannot take); fewer and the plan fails.
    let min_slots =
        slot_size * ((facts.experts_used.max(1) * 11).div_ceil(10) * facts.moe_layers) as f64;
    // The VRAM a token of context takes: the indexer keys of the model and
    // of its MTP block. Their K and V are in RAM.
    let keys_per_token = parts.indexer_per_token + parts.drafter_per_token;
    let near_bytes = parts.kv_per_token * MOE_NEAR_TOKENS as f64;

    // Ares' plan for a mixture may take what the device has, without the
    // 256 MiB the dense plan leaves unreserved (150 to 210 MiB stayed free).
    let budget = vram_budget(env).map(|(u, d)| (u + UNRESERVED, d));
    // The plan's room for expert slots before the context: the device less
    // the dense layers, the recurrent state, the drafter (its experts take
    // slots of their own), the images, the step buffers, the plan's own
    // overhead and the K and V of page 0.
    let room = budget.as_ref().ok().map(|(u, _)| {
        (*u as f64
            - parts.weights
            - state
            - parts.drafter
            - parts.images
            - parts.buffers
            - overhead
            - near_bytes)
            .max(0.0)
    });
    // Without a context Ares takes the one it wishes for as far as its indexer
    // keys fit in half of the room above the slots' floor (`plan::key_pages`,
    // `ContextPlan::new`); fewer than 8,192 tokens and the load fails.
    let (context, chosen_by_ares) = match inputs.context {
        Some(c) => (c, false),
        None => (
            room.map_or(wished, |r| {
                moe_default_context(r - min_slots, keys_per_token, inputs.parallel, wished)
            }),
            true,
        ),
    };
    let too_short = chosen_by_ares && context < MOE_LEAST_CONTEXT.min(trained);
    let ctx = context as f64;
    let kv_total = parts.kv_per_token * ctx;
    let indexer = parts.indexer_per_token * ctx;
    let drafter = parts.drafter + parts.drafter_per_token * ctx;
    // Only page 0's K and V stay in VRAM; the rest of the model's and all
    // of the MTP block's are in RAM.
    let near = kv_total.min(near_bytes);
    let far = (kv_total - near + parts.drafter_kv_per_token * ctx) as u64;
    // What the slots get: the room less the keys of the whole context and
    // the step buffers that grow with it.
    let step_context = MOE_STEP_PER_TOKEN * ctx;
    let mut slot_bytes = room.map_or(0.0, |r| (r - keys_per_token * ctx - step_context).max(0.0));
    // A load of this file with the same K/V format, parallel requests,
    // drafter and step rows: the slots Ares made, or its own room for them,
    // moved by what the budget and the context's share in VRAM changed since.
    // With the bytes comes the size of a slot.
    let calibrated = measured.and_then(|m| {
        let same = m.kv.as_ref() == Some(&inputs.kv)
            && m.parallel.unwrap_or(1) == inputs.parallel
            && m.mtp.unwrap_or(false) == (inputs.mtp || inputs.drafter_expert_bytes > 0)
            && {
                // A card whose own default is wider than 512 says so in its load.
                let then = m.moe_ubatch.unwrap_or(MOE_OWN_ROWS);
                then == inputs.ubatch.clamp(64, then.max(MOE_OWN_ROWS))
            };
        let (room_then, may_take, u, near_then) = (
            m.moe_slot_room?,
            m.plan_may_take?,
            budget.as_ref().ok()?.0,
            m.kv_near_tokens?,
        );
        if !same {
            return None;
        }
        let ctx_then = m.context.unwrap_or(context) as f64;
        // What the context took of the room then and takes now. A load from
        // before Ares moved a mixture's K and V to RAM (prometheion/ares#201)
        // kept more pages in VRAM, and its MTP block's K and V too.
        let moved = near_then > MOE_NEAR_TOKENS;
        let drafter_then = parts.drafter_per_token
            + if moved {
                parts.drafter_kv_per_token
            } else {
                0.0
            };
        let share_then = parts.kv_per_token * (near_then as f64).min(ctx_then)
            + (parts.indexer_per_token + drafter_then) * ctx_then;
        let share_now = near + keys_per_token * ctx;
        // The MoE budget already has the unreserved part back: it is what
        // Ares calls "a plan may take".
        let budget_now = u as f64;
        let change = (budget_now - may_take as f64) - (share_now - share_then);
        let (bytes_then, size) = match (m.moe_slots, m.moe_slot_bytes) {
            (Some(slots), Some(bytes)) if slots > 0 => (bytes, bytes as f64 / slots as f64),
            _ => (room_then, slot_size),
        };
        Some(((bytes_then as f64 + change).max(0.0), size))
    });
    // The K and V Ares kept in VRAM at that load: page 0 and as many more as
    // its own timing said pay. Its line counts the model's own indexer keys with
    // them, not the MTP block's.
    let near_made = calibrated
        .and(measured)
        .filter(|m| m.kv_near_tokens == Some(MOE_NEAR_TOKENS))
        .and_then(|m| {
            let ctx_then = m.context.unwrap_or(context) as f64;
            Some((m.kv_per_1000? as f64 / 1000.0 - parts.indexer_per_token) * ctx_then)
        })
        .map_or(near, |made| made.max(near).min(kv_total));
    let mut made_size = slot_size;
    if let Some((bytes, size)) = calibrated {
        slot_bytes = bytes;
        made_size = size;
    }
    // Rounded, so that an unchanged load gives the very slots Ares made.
    let slot_count = ((slot_bytes / made_size.max(1.0) + 0.01) as u64)
        .min(facts.expert_count * facts.moe_layers);
    let in_vram = ((slot_count as f64 * expert_size) as u64).min(facts.expert_bytes);
    let experts_left = facts.expert_bytes.saturating_sub(in_vram);
    let fixed = parts.weights + drafter + parts.buffers + parts.images + state + indexer;

    // RAM: what the engine needs to run and the context beyond VRAM come
    // first; the expert tier takes the rest, the prompt cache what it leaves.
    let mut ram_segments = Vec::new();
    if inputs.projector_bytes > 0 && !inputs.projector_in_vram {
        ram_segments.push(Segment {
            key: "projector",
            label: "Image projector",
            bytes: inputs.projector_bytes,
            detail: "projector weights, uploaded for each new image".into(),
            elastic: false,
        });
    }
    if inputs.cache {
        ram_segments.push(Segment {
            key: "transit",
            label: "Cache transfers",
            bytes: (parts.recurrent * 3.0) as u64,
            detail: "checkpoints on their way to the prompt cache on disk".into(),
            elastic: false,
        });
    }
    ram_segments.push(Segment {
        key: "buffers",
        label: "Step buffers",
        bytes: (moe_ram_step_buffers(&inputs.kv.0) * MIB as f64) as u64,
        detail: "host-side buffers of a step".into(),
        elastic: false,
    });
    ram_segments.push(Segment {
        key: "buffers",
        label: "Step record",
        bytes: MOE_STEP_RECORD,
        detail: "the record of a prompt step of the whole prompt batch and the read-back buffers, which Ares books before anything else".into(),
        elastic: false,
    });
    // Measured 145.4 MiB with 112.6 MiB of recurrent state per sequence.
    ram_segments.push(Segment {
        key: "transit",
        label: "Prompt cache floor",
        bytes: (parts.recurrent + 32.8 * MIB as f64) as u64,
        detail:
            "a checkpoint place and pages the prompt cache keeps whatever the expert tier holds"
                .into(),
        elastic: false,
    });
    let floor = moe_ram_floor(facts, slot_count).min(experts_left);
    if floor > 0 {
        ram_segments.push(Segment {
            key: "experts",
            label: "Expert tier floor",
            bytes: floor,
            detail: format!(
                "the experts a step can pick that the VRAM slots do not hold ({} rows of {} in each layer, and {} free): the tier never gives them back",
                MOE_STEP_ROWS, facts.experts_used, MOE_FREE_SLOTS
            ),
            elastic: false,
        });
    }
    if far > 0 {
        ram_segments.push(Segment {
            key: "context",
            label: "Context beyond VRAM",
            bytes: far,
            detail: "K and V of every page after the first, locked in RAM as requests grow".into(),
            elastic: false,
        });
    }
    let required: u64 = ram_segments.iter().map(|s| s.bytes).sum();
    let (ram_limit, mut ram_detail) = ram_budget(inputs, env);
    let (ram_status, ram_spare, tier) = match ram_limit {
        Some(b) if required > b => ("over", Some(b as i64 - required as i64), floor),
        Some(b) => {
            let free = b - required;
            let above_floor = free.min(experts_left - floor);
            let tier = floor + above_floor;
            if above_floor > 0 {
                ram_segments.push(Segment {
                    key: "experts",
                    label: "Expert tier",
                    bytes: above_floor,
                    detail: format!(
                        "{} more experts that have no slot in VRAM",
                        tokens((above_floor as f64 / expert_size.max(1.0)) as u64)
                    ),
                    elastic: true,
                });
            }
            if free > above_floor {
                ram_segments.push(prompt_cache_segment(free - above_floor));
            }
            ("fits", Some(free as i64), tier)
        }
        None => ("unknown", None, 0),
    };
    let on_ssd = experts_left.saturating_sub(tier);
    if ram_status == "over" {
        ram_detail = format!(
            "it needs {} of RAM to run, more than {}.",
            gib(required),
            ram_detail
        );
    }

    let mut buffers = parts.buffers + step_context + overhead;
    if let (Some(_), Ok((usable, _))) = (calibrated, &budget) {
        // The slots are Ares' own then and fill its plan; the buffers and the
        // plan's overhead are worked out, and take no more than is left.
        let others = parts.weights + near_made + indexer + state + drafter + parts.images;
        buffers = buffers.min((*usable as f64 - slot_bytes - others).max(0.0));
    }
    let mut vram_segments = vec![
        Segment {
            key: "weights",
            label: "Dense layers",
            bytes: parts.weights as u64,
            detail: "attention, routers, shared experts and the token table".into(),
            elastic: false,
        },
        Segment {
            key: "context",
            label: "Context (K/V cache)",
            bytes: (near_made + indexer) as u64,
            detail: format!(
                "the indexer keys of {} tokens and the K and V of the first {}; the rest of the K and V is in RAM",
                tokens(context),
                if near_made > near {
                    "pages, as many as Ares kept in VRAM when it loaded this file"
                } else {
                    "page"
                }
            ),
            elastic: false,
        },
        Segment {
            key: "state",
            label: "Per-request state",
            bytes: state as u64,
            detail: format!(
                "{} parallel × {} of recurrent state",
                inputs.parallel,
                gib(parts.recurrent as u64)
            ),
            elastic: false,
        },
        Segment {
            key: "drafter",
            label: "Drafter",
            bytes: drafter as u64,
            detail: if inputs.model_drafter {
                "the MTP block: its weights, buffers and its own K and V".into()
            } else {
                "no model drafter".into()
            },
            elastic: false,
        },
        Segment {
            key: "images",
            label: "Images",
            bytes: parts.images as u64,
            detail: format!(
                "tower scratch for {} tokens per image",
                tokens(inputs.image_max_tokens)
            ),
            elastic: false,
        },
        Segment {
            key: "buffers",
            label: "Working buffers",
            bytes: buffers as u64,
            detail: format!(
                "step buffers for {} rows and the plan's own scratch",
                moe_own_rows(inputs.ubatch)
            ),
            elastic: false,
        },
        Segment {
            key: "experts",
            label: "Expert slots",
            bytes: slot_bytes as u64,
            detail: format!(
                "{} of {} experts ({} a layer); the GPU's room after everything else",
                tokens(slot_count),
                tokens(facts.expert_count * facts.moe_layers),
                facts.expert_count
            ),
            elastic: true,
        },
    ];
    vram_segments.retain(|s| s.bytes > 0);
    let used: u64 = vram_segments.iter().map(|s| s.bytes).sum();

    let total = facts.expert_bytes;
    let mut suggestions = Vec::new();
    let (vram, mut status, mut headline) = match &budget {
        Ok((usable, detail)) => {
            let over = slot_bytes < min_slots || too_short;
            let headline = if too_short {
                format!(
                    "Won't load without a context: the indexer keys of only {} tokens fit in half of the VRAM above the expert slots a step needs, fewer than the {} Ares serves a model with. Set a context to load it all the same.",
                    tokens(context),
                    tokens(MOE_LEAST_CONTEXT.min(trained))
                )
            } else if over {
                format!(
                    "Won't load: after the dense layers and the context, {} of VRAM is left for expert slots, less than the {} one step needs.",
                    gib(slot_bytes as u64),
                    gib(min_slots as u64)
                )
            } else if on_ssd > 0 {
                format!(
                    "Loads, but {} % of the experts ({}) are read from the SSD while it runs, which slows generation.",
                    percent(on_ssd, total),
                    gib(on_ssd)
                )
            } else {
                format!(
                    "Loads. Experts: {} % in VRAM, {} % in RAM, none read from the SSD.",
                    percent(in_vram, total),
                    percent(tier, total)
                )
            };
            if over {
                if inputs.parallel > 1 {
                    suggestions.push(format!(
                        "Run fewer parallel requests ({} each needs {}).",
                        inputs.parallel,
                        gib(parts.recurrent as u64)
                    ));
                }
                suggestions.push("A shorter context needs fewer indexer keys in VRAM.".into());
                suggestions.push("Use a smaller quantization of the model.".into());
            }
            let status = if over {
                "over"
            } else if on_ssd > 0 {
                "tight"
            } else {
                "fits"
            };
            (
                Some(Pool {
                    budget: Some(*usable),
                    budget_detail: detail.clone(),
                    used,
                    spare: Some(*usable as i64 - used as i64),
                    status,
                    segments: vram_segments,
                }),
                status,
                headline,
            )
        }
        Err(error) => {
            notes.push(format!(
                "No GPU reading ({error}), so the expert slots cannot be worked out."
            ));
            (
                Some(Pool {
                    budget: None,
                    budget_detail: error.clone(),
                    used,
                    spare: None,
                    status: "unknown",
                    segments: vram_segments,
                }),
                "unknown",
                format!(
                    "Needs about {} of VRAM before expert slots.",
                    gib(fixed as u64)
                ),
            )
        }
    };
    if ram_status == "over" {
        status = "over";
        headline = format!("Won't load: {ram_detail}");
        if far > 0 {
            suggestions.push("Lower the context: the part beyond VRAM is kept in RAM.".into());
        }
        suggestions.push("Raise this configuration's RAM budget.".into());
    } else if on_ssd > 0 && status != "over" {
        let all_in_ram = required + experts_left;
        let machine = env.host.ram_available + env.host.ares_ram;
        suggestions.push(format!(
            "A RAM budget of {} or more keeps every expert in RAM{}.",
            gib(all_in_ram),
            if machine > 0 {
                format!(" ({} is free on this machine)", gib(machine))
            } else {
                String::new()
            }
        ));
        if far > 0 {
            suggestions.push(format!(
                "A shorter context leaves more RAM for experts: the {} beyond VRAM is kept in RAM.",
                gib(far)
            ));
        }
    }

    // The K and V after page 0 are booked in RAM before the expert tier, and
    // the indexer keys of every token in VRAM beside the slots' floor: the
    // longest context is the shorter of the two.
    let max_fit = ram_limit.map(|b| {
        let others = required.saturating_sub(far) as f64;
        let far_per_token = parts.kv_per_token + parts.drafter_kv_per_token;
        let in_ram = if far_per_token > 0.0 {
            (b as f64 - others).max(0.0) / far_per_token + MOE_NEAR_TOKENS as f64
        } else {
            f64::MAX
        };
        let in_vram = match room {
            Some(r) if keys_per_token > 0.0 => (r - min_slots).max(0.0) / keys_per_token,
            _ => f64::MAX,
        };
        let most = trained.saturating_mul(inputs.parallel);
        ((in_ram.min(in_vram) as u64).min(most) / 1024) * 1024
    });
    if chosen_by_ares && !too_short {
        notes.push(format!(
            "No context set: Ares takes {} tokens, {}; their K and V are in RAM and their indexer keys in VRAM.",
            tokens(context),
            if context >= trained {
                "the model's own"
            } else {
                "as many as the indexer keys fit in half of the VRAM above the expert slots a step needs"
            }
        ));
    }
    if facts.ngram_table_bytes > 0 {
        notes.push(format!(
            "The {} n-gram table is read from the SSD row by row as tokens need it; it takes no VRAM or locked RAM.",
            gib(facts.ngram_table_bytes)
        ));
    }

    let (source, basis) = match (calibrated, measured) {
        (Some(_), Some(m)) => (
            "measured",
            format!(
                "Calibrated by the expert slots Ares made when it loaded this file with these settings{}, moved by what the VRAM budget and context changed since.",
                if m.measured_at > 0 { format!(" ({})", ago(m.measured_at)) } else { String::new() }
            ),
        ),
        _ => (
            "rough",
            "Worked out from the model file and Ares' placement rules for Flash-Next, checked against eight real Flash-Next loads (docs/research/memory-measurements.md). A load with the same K/V format, parallel requests, drafter and step rows makes it measured.".to_owned(),
        ),
    };
    Estimate {
        source,
        basis,
        status,
        headline,
        model: Some(model_info),
        vram,
        ram: Some(Pool {
            budget: ram_limit,
            budget_detail: ram_detail,
            used: required,
            spare: ram_spare,
            status: ram_status,
            segments: ram_segments,
        }),
        experts: Some(ExpertPlacement {
            total,
            in_vram,
            in_ram: tier,
            on_ssd,
            expert_bytes: expert_size as u64,
            count: facts.expert_count,
            used_per_token: facts.experts_used,
            layers: facts.moe_layers,
            ngram_table: facts.ngram_table_bytes,
            context_in_vram: near_made as u64,
            context_in_ram: far,
        }),
        context: Some(ContextInfo {
            requested: inputs.context,
            used: context,
            chosen_by_ares,
            max_fit,
            trained,
            per_1000_tokens: ((parts.kv_per_token + parts.indexer_per_token) * 1000.0) as u64,
        }),
        suggestions,
        notes,
        dflash_form: None,
        dflash_max_fit: Vec::new(),
    }
}

fn ago(at: u64) -> String {
    let seconds = now_secs().saturating_sub(at);
    match seconds {
        0..=119 => "just now".into(),
        120..=7199 => format!("{} minutes ago", seconds / 60),
        7200..=172_799 => format!("{} hours ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real Ares log of a Qwen3.8 27B IQ3_XXS load on an RTX 4080
    /// (2026-11-29), trimmed to the lines the recorder reads.
    const LOAD: &[&str] = &[
        r#"{"fields":{"message":"opened the model file","path":"/models/test.gguf","architecture":"qwen35","size":"10.18 GiB"}}"#,
        r#"{"fields":{"message":"images: the projector's tower (27 blocks), images of 8 to 1024 rows, its weights in RAM, uploaded block by block for every new image (190.9 MiB of VRAM and 885.6 MiB of page-locked RAM)"}}"#,
        r#"{"fields":{"message":"device 0: NVIDIA GeForce RTX 4080, compute capability 8.9, 14.30 GiB of 15.62 GiB free, memory interface 256 bit at 11201 MHz, PCI 0000:01:00.0 (16.0 GT/s PCIe x16); a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 14.30 GiB"}}"#,
        r#"{"fields":{"message":"plan: context of 90112 tokens for all sequences together (as asked), 705 pages; a request holds at most 90112 tokens; 1 sequence at once (as asked)"}}"#,
        r#"{"fields":{"message":"plan: K in q8, V in q8; drafts from the model's MTP block on device 0 (a vocabulary of 57903 tokens) and from earlier text, windows of up to 8 rows; whose drafts and how many are chosen for every step"}}"#,
        r#"{"fields":{"message":"plan: RAM, at most 16.00 GiB for the engine (as asked): 10.8 MiB for its step buffers, 398.7 MiB for the token embedding table and the rows of a step (locked at load), at most 448.9 MiB for checkpoints in transit between RAM and the prompt cache's store on SSD"}}"#,
        r#"{"fields":{"message":"device 0 (NVIDIA GeForce RTX 4080): weights 9.88 GiB in 3.7 s (of which the MTP block 334.7 MiB), token embedding 397.9 MiB in page-locked RAM (398.7 MiB locked, with the rows of a step; 57903 rows on the device (92.8 MiB)), recurrent state 149.6 MiB (149.6 MiB per sequence), K and V 3.03 GiB (34.3 MiB per 1000 tokens), exact K/V entries 5.0 MiB, step scratch 244.5 MiB, everything else 218.7 MiB; taken 13.53 GiB, free 780.3 MiB"}}"#,
    ];

    pub(super) fn approx(actual: u64, expected_mib: f64) {
        let actual_mib = actual as f64 / MIB as f64;
        assert!(
            (actual_mib - expected_mib).abs() <= expected_mib * 0.002 + 0.2,
            "{actual_mib} MiB, expected {expected_mib}"
        );
    }

    #[test]
    fn the_recorder_reads_a_real_load() {
        let mut recorder = LoadRecorder::default();
        let mut done = None;
        for line in LOAD {
            if let Some(load) = recorder.observe(line) {
                done = Some(load);
            }
        }
        let load = done.expect("a complete measurement");
        assert_eq!(load.model_path, "/models/test.gguf");
        assert!(load.missing_lines().is_empty());
        assert_eq!(load.device_name.as_deref(), Some("NVIDIA GeForce RTX 4080"));
        approx(load.cuda_total.unwrap(), 15.62 * 1024.0);
        approx(load.engine_held.unwrap(), 238.0);
        approx(load.plan_may_take.unwrap(), 14.30 * 1024.0);
        assert_eq!(load.context, Some(90112));
        assert_eq!(load.parallel, Some(1));
        assert_eq!(load.kv, Some(("q8".into(), "q8".into())));
        assert_eq!(load.mtp, Some(true));
        assert_eq!(load.draft_rows, Some(57903));
        assert_eq!(load.window, Some(8));
        assert_eq!(load.image_rows, Some(1024));
        approx(load.images.unwrap(), 190.9);
        approx(load.ram_projector.unwrap(), 885.6);
        approx(load.weights.unwrap(), 9.88 * 1024.0);
        approx(load.recurrent_per_sequence.unwrap(), 149.6);
        approx(load.kv_per_1000.unwrap(), 34.3);
        approx(load.taken.unwrap(), 13.53 * 1024.0);
        approx(load.ram_step_buffers.unwrap(), 10.8);
        approx(load.ram_embedding.unwrap(), 398.7);
        approx(load.ram_transit.unwrap(), 448.9);
    }

    #[test]
    fn a_reworded_load_line_is_noticed() {
        let read = |from: &str, to: &str| {
            let mut recorder = LoadRecorder::default();
            LOAD.iter()
                .find_map(|line| recorder.observe(&line.replace(from, to)))
                .map(|load| load.missing_lines())
        };
        assert_eq!(read("", ""), Some(vec![]));
        for (from, to, line) in [
            ("a plan may take", "room for", "device 0: … a plan may take"),
            ("plan: context of", "plan: room for", "plan: context of"),
            ("plan: K in", "plan: keys in", "plan: K in"),
        ] {
            assert_eq!(read(from, to), Some(vec![line]), "{from}");
        }
        // No measurement at all; the model's status shows that one was due
        // (`logwatch`).
        assert_eq!(read("opened the model file", "reading the model"), None);
        assert_eq!(read("; taken ", "; used "), None);
    }

    #[test]
    fn a_line_without_a_load_in_progress_is_ignored() {
        let mut recorder = LoadRecorder::default();
        assert!(recorder.observe(LOAD[6]).is_none());
    }

    /// Facts of the Qwen3.8 27B IQ3_XXS file, as read by `easy-ares
    /// model-info`.
    fn qwen27b() -> ModelFacts {
        ModelFacts {
            architecture: "qwen35".into(),
            name: Some("Qwen3.8-27B".into()),
            trained_context: 262_144,
            tensor_bytes: (10.17 * GIB as f64) as u64,
            token_embd_bytes: (397.9 * MIB as f64) as u64,
            vocab: 248_320,
            mtp_bytes: (334.7 * MIB as f64) as u64,
            expert_bytes: 0,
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

    /// Facts of the Muse Glimmer 1.5 30B UD-IQ3_M file, as read by
    /// `easy-ares model-info`: 52 attention layers, 39 of them sliding.
    pub(super) fn muse_glimmer() -> ModelFacts {
        ModelFacts {
            architecture: "muse-glimmer".into(),
            name: Some("Muse-Glimmer-1.5-30B".into()),
            trained_context: 1_048_576,
            tensor_bytes: (12.42 * GIB as f64) as u64,
            token_embd_bytes: (721.4 * MIB as f64) as u64,
            vocab: 202_048,
            attention_layers: 52,
            kv_heads: 2,
            key_length: 128,
            value_length: 128,
            sliding_layers: 39,
            sliding_window: 2048,
            ..Default::default()
        }
    }

    #[test]
    fn muse_glimmer_facts_come_from_its_sliding_window_pattern() {
        // A GGUF header: the architecture, the window and a pattern of four
        // layers, three sliding (a boolean array).
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GGUF");
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&3u64.to_le_bytes());
        let string = |out: &mut Vec<u8>, s: &str| {
            out.extend_from_slice(&(s.len() as u64).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        };
        string(&mut bytes, "general.architecture");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        string(&mut bytes, "muse-glimmer");
        string(&mut bytes, "muse-glimmer.attention.sliding_window");
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&2048u32.to_le_bytes());
        string(&mut bytes, "muse-glimmer.attention.sliding_window_pattern");
        bytes.extend_from_slice(&9u32.to_le_bytes());
        bytes.extend_from_slice(&7u32.to_le_bytes());
        bytes.extend_from_slice(&4u64.to_le_bytes());
        bytes.extend_from_slice(&[1, 1, 1, 0]);
        let layout = crate::gguf::parse_layout(&bytes, bytes.len() as u64).unwrap();
        let facts = ModelFacts::from_layout(&layout);
        assert_eq!((facts.sliding_layers, facts.sliding_window), (3, 2048));
        assert!(facts.supported());
    }

    #[test]
    fn muse_glimmer_keeps_its_sliding_layers_in_a_ring_per_request() {
        let facts = muse_glimmer();
        let mut notes = Vec::new();
        let q8 = Inputs::from_options(&BTreeMap::new(), &facts, None, &mut notes);
        let parts = formula(&facts, &q8);
        // q8 is 1 byte a value plus a scale per 32 values.
        let cell = 2.0 * 256.0 * kv_element_bytes("q8");
        // Only the 13 global layers keep the full context.
        assert_eq!(parts.kv_per_token, 13.0 * cell);
        // A ring of 16 window pages, 4 pages of a 512-row step and a guard
        // page of 128 cells (Ares: 21 pages), for each of the 39 layers.
        assert_eq!(parts.recurrent, (21 * 128 * 39) as f64 * cell);
        assert_eq!(state_name(&facts), "sliding-window K/V");
        // q4 has a tile mean: no ring, every layer in the pages, which costs
        // more than q8 at any long context.
        let options = BTreeMap::from([("kv".to_owned(), Value::from("q4"))]);
        let q4 = Inputs::from_options(&options, &facts, None, &mut notes);
        let tiled = formula(&facts, &q4);
        assert_eq!(tiled.recurrent, 0.0);
        assert_eq!(
            tiled.kv_per_token,
            52.0 * 2.0 * 256.0 * kv_element_bytes("q4")
        );
        assert!(tiled.kv_per_token > parts.kv_per_token);
        // A context no larger than the ring keeps the pages.
        let short = BTreeMap::from([("context".to_owned(), Value::from(2048))]);
        let short = Inputs::from_options(&short, &facts, None, &mut notes);
        assert_eq!(formula(&facts, &short).kv_per_token, 52.0 * cell);
        assert_eq!(state_per_request(&facts, "q8"), parts.recurrent as u64);
    }

    #[test]
    fn a_measured_load_gives_the_context_ares_chooses() {
        // Muse Glimmer on Ares b1d142c5, loaded twice: Ares planned 184 MiB
        // above what it took (not the usual 112), and chose 219,136 tokens
        // with 13.93 GiB to plan on, then 225,280 with 13.97 GiB.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muse.gguf");
        std::fs::write(&path, b"GGUF").unwrap();
        let opened = format!(
            r#"{{"fields":{{"message":"opened the model file","path":"{}"}}}}"#,
            path.display()
        );
        let lines = [
            opened.as_str(),
            r#"{"fields":{"message":"device 0: NVIDIA GeForce RTX 4080 on CUDA, Ada (8.9, RTX 40), 13.93 GiB of 15.62 GiB free, memory interface 256 bit at 11201 MHz; a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 13.93 GiB"}}"#,
            r#"{"fields":{"message":"plan: context of 219136 tokens for all sequences together, 1713 pages; a request holds at most 219136 tokens; 1 sequence at once (as asked)"}}"#,
            r#"{"fields":{"message":"plan: K in q8, V in q8; no model drafter (the file has no MTP block): no speculation"}}"#,
            r#"{"fields":{"message":"estimate, device 0: weights 11.71 GiB, step scratch and small buffers 474.6 MiB, recurrent state 54.4 MiB per sequence, K and V 6.7 MiB per 1000 tokens; with this plan 13.68 GiB of the 13.93 GiB a plan may take"}}"#,
            r#"{"fields":{"message":"device 0 (NVIDIA GeForce RTX 4080): weights 11.72 GiB in 1.5 s, recurrent state 54.4 MiB (54.4 MiB per sequence), K and V 1.44 GiB (6.7 MiB per 1000 tokens), step scratch 242.5 MiB, everything else 46.9 MiB; taken 13.50 GiB, free 436.4 MiB"}}"#,
        ];
        let mut recorder = LoadRecorder::default();
        let load = lines
            .iter()
            .find_map(|line| recorder.observe(line))
            .expect("a complete measurement");
        approx(load.planned.unwrap(), 13.68 * 1024.0);

        // The second load's reading: 1453 MiB used, Ares unloaded.
        let reading = GpuReading {
            used: 1453 * MIB,
            ..rtx4080(0, 0)
        };
        let mut machine = env(vec![reading], Some("14.8G"));
        machine.measured = Some(load);
        let options = BTreeMap::from([
            ("kv".to_owned(), Value::from("q8")),
            ("parallel".to_owned(), Value::from(1)),
        ]);
        let e = estimate_facts(&path, &muse_glimmer(), &options, None, &machine);
        assert_eq!(e.source, "measured");
        let context = e.context.unwrap();
        assert!(context.chosen_by_ares);
        let off = context.used as f64 / 225_280.0 - 1.0;
        assert!(off.abs() < 0.01, "{} tokens", context.used);
    }

    /// Mistral 5 Nano UD-Q4_K_XL (Ares' table of its tensors): what Ares
    /// booked for it on an RTX 5060 Ti with 4 requests in q8
    /// (`docs/dev/experiments/mistral-5-nano.md`, 2026-12-29).
    #[test]
    fn mistral_5_nano_is_read_from_its_own_names_and_books_what_ares_booked() {
        let mut layout = GgufLayout::default();
        for (key, value) in [
            ("general.architecture", serde_json::json!("nemochonk")),
            ("nemochonk.block_count", serde_json::json!(40)),
            ("nemochonk.context_length", serde_json::json!(1_048_576)),
            ("nemochonk.embedding_length", serde_json::json!(3072)),
            ("nemochonk.expert_count", serde_json::json!(512)),
            ("nemochonk.expert_used_count", serde_json::json!(10)),
            ("nemochonk.attention.key_length", serde_json::json!(256)),
            ("nemochonk.attention.value_length", serde_json::json!(256)),
            (
                "nemochonk.attention.indexer.key_length",
                serde_json::json!(128),
            ),
            ("nemochonk.ssm.time_step_rank", serde_json::json!(24)),
            ("nemochonk.ssm.state_size", serde_json::json!(128)),
            ("nemochonk.ssm.inner_size", serde_json::json!(1536)),
            ("nemochonk.ssm.conv_kernel", serde_json::json!(4)),
        ] {
            layout.metadata.insert(key.into(), value);
        }
        let attention = [3, 7, 12, 17, 22, 27, 32, 36];
        let bare = [0, 1, 2, 6, 11, 16, 21, 26, 31, 35, 38, 39];
        layout.int_arrays.insert(
            "nemochonk.attention.head_count_kv".into(),
            (0..40).map(|l| attention.contains(&l) as u64).collect(),
        );
        let mut add = |name: String, dims: &[u64], bytes: u64| {
            layout.tensors.push(crate::gguf::TensorInfo {
                name,
                dims: dims.to_vec(),
                kind: 0,
                bytes,
            });
        };
        add(
            "token_embd.weight".into(),
            &[3072, 262_144],
            816 * MIB, // 0.797 GiB in Q8_0
        );
        add("output.weight".into(), &[3072, 262_144], 4_592_200_000);
        for l in 0..40u64 {
            add(format!("blk.{l}.attn_k.weight"), &[3072, 256], 0);
            if attention.contains(&l) {
                add(format!("blk.{l}.indexer.attn_k.weight"), &[3072, 128], 0);
            } else {
                add(format!("blk.{l}.ssm_a.weight"), &[24], 0);
                add(format!("blk.{l}.ssm_conv1d.weight"), &[4, 16_896], 0);
            }
            if !bare.contains(&l) {
                for half in ["up", "down"] {
                    add(
                        format!("blk.{l}.ffn_{half}_exps.weight"),
                        &[768, 4096, 512],
                        816 * MIB,
                    );
                }
            }
        }
        let facts = ModelFacts::from_layout(&layout);
        assert!(facts.supported() && facts.is_moe());
        assert_eq!(
            (
                facts.attention_layers,
                facts.indexer_layers,
                facts.recurrent_layers,
                facts.moe_layers,
                facts.kv_heads
            ),
            (8, 8, 32, 28, 1)
        );
        approx(facts.expert_size() as u64, 3.1875);

        let mut inputs = flash_inputs(1_048_576, 44 * GIB);
        inputs.keys = "f16".into();
        inputs.parallel = 4;
        inputs.model_drafter = false;
        inputs.drafter_file_bytes = 0;
        let parts = formula(&facts, &inputs);
        // "Recurrent state of 4 sequences 121 MiB", "indexer's keys: 256 bytes
        // a cell and layer, 2.0 GiB", step buffers 636 and 444 MiB.
        approx((parts.recurrent * 4.0) as u64, 121.0);
        approx((parts.indexer_per_token * 1_048_576.0) as u64, 2048.0);
        for (context, booked) in [(1_048_576.0, 636.0), (262_144.0, 444.0)] {
            approx(
                (parts.buffers + MOE_STEP_PER_TOKEN * context) as u64,
                booked,
            );
        }
        // K and V: 544 bytes a cell and layer in q8.
        assert!((parts.kv_per_token / 8.0 / 544.0 - 1.0).abs() < 0.03);
        // Its MTP block is one more attention layer.
        inputs.model_drafter = true;
        let parts = formula(&facts, &inputs);
        assert_eq!(parts.drafter_per_token, 256.0);
        assert_eq!(parts.drafter_kv_per_token, parts.kv_per_token / 8.0);
    }

    /// Ares 0.2 takes 262,144 tokens where no context is named, for the models
    /// it has a default of, and more for many named requests.
    #[test]
    fn the_default_context_follows_the_build() {
        let mut moe = flash_next();
        assert_eq!(moe.default_context(None), 262_144);
        moe.trained_context = 1_048_576;
        assert_eq!(moe.default_context(None), 262_144);
        assert_eq!(moe.default_context(Some(4)), 262_144);
        assert_eq!(moe.default_context(Some(8)), 524_288);
        assert_eq!(moe.default_context(Some(64)), 1_048_576);
        moe.architecture = "nemochonk".into();
        assert_eq!(moe.default_context(None), 1_048_576);

        // The estimate: a card that holds the keys of more than that.
        let mut facts = flash_next();
        facts.trained_context = 1_048_576;
        let card = GpuReading {
            index: 0,
            name: "test card".into(),
            total: 32 * GIB,
            reserved: 0,
            used: 0,
            display_active: false,
            ares_used: 0,
        };
        let context = |default_contexts: bool| {
            let env = Environment {
                default_contexts,
                ..super::tests::env(vec![card.clone()], None)
            };
            let options = BTreeMap::from([("parallel".to_owned(), Value::from(1))]);
            estimate_facts(Path::new("/m.gguf"), &facts, &options, None, &env)
                .context
                .unwrap()
                .used
        };
        assert_eq!(context(true), 262_144);
        assert!(context(false) > 262_144);
    }

    /// Facts of the Qwen3.8 Flash-Next UD-IQ4_XS files (four parts), as read
    /// by `easy-ares model-info`.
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

    fn flash_inputs(context: u64, ram: u64) -> Inputs {
        Inputs {
            context: Some(context),
            parallel: 1,
            kv: ("q8".into(), "q8".into()),
            keys: "f32".into(),
            mtp: false,
            drafter_file_bytes: 889_017_216,
            drafter_expert_bytes: 675 * MIB,
            model_drafter: true,
            dflash: None,
            dflash_form: DraftForm::AsIs,
            draft_rows: 248_320,
            ubatch: 512,
            window: 4,
            projector_bytes: 0,
            image_max_tokens: 4096,
            projector_in_vram: false,
            cache: true,
            ram_limit: Some(ram),
        }
    }

    fn flash_estimate(context: u64, ram: u64) -> Estimate {
        let facts = flash_next();
        let inputs = flash_inputs(context, ram);
        let parts = formula(&facts, &inputs);
        let mut machine = env(vec![rtx4080(800 * MIB, 0)], Some("14.8G"));
        machine.host.ram_available = 60 * GIB;
        estimate_moe(
            Value::Null,
            &facts,
            &inputs,
            &parts,
            &machine,
            None,
            facts.trained_context,
            Vec::new(),
        )
    }

    #[test]
    fn flash_next_keeps_experts_and_the_ngram_table_out_of_the_dense_part() {
        let parts = formula(&flash_next(), &flash_inputs(131_072, 32 * GIB));
        // Dense layers only: no token table, experts or n-gram table. Ares
        // measured 3.85 GiB.
        approx(parts.weights as u64, 3.85 * 1024.0);
        // Ares: 13.9 MiB of K, V and indexer keys per 1000 cells.
        approx(
            ((parts.kv_per_token + parts.indexer_per_token) * 1000.0) as u64,
            13.6,
        );
    }

    #[test]
    fn flash_next_places_experts_in_vram_then_ram_then_the_ssd() {
        let e = flash_estimate(131_072, 32 * GIB);
        let x = e.experts.as_ref().unwrap();
        assert_eq!(x.in_vram + x.in_ram + x.on_ssd, x.total);
        let vram = e.vram.as_ref().unwrap();
        // The GPU is filled up to its budget with expert slots.
        assert!(vram.used <= vram.budget.unwrap());
        assert!(vram.budget.unwrap() - vram.used < MIB);
        assert!(x.in_vram > 7 * GIB, "{x:?}");
        // 56.2 GiB of experts: about 7.4 in VRAM and 29.3 in a 32 GiB RAM
        // budget (less the step record) leave about 19.5 GiB on the SSD. It
        // loads, slower.
        assert!(x.on_ssd > 18 * GIB && x.on_ssd < 21 * GIB, "{x:?}");
        assert_eq!(e.status, "tight");
        // Most of the context is in RAM, ahead of the expert tier.
        assert!(x.context_in_ram > x.context_in_vram);
        assert_eq!(x.ngram_table, 28_800_138_240);

        // With RAM for every expert, nothing is read from the SSD.
        let roomy = flash_estimate(131_072, 52 * GIB);
        assert_eq!(roomy.experts.unwrap().on_ssd, 0);
        assert_eq!(roomy.status, "fits");
    }

    fn near(actual: u64, measured: u64, share: f64) {
        let off = (actual as f64 - measured as f64).abs() / measured as f64;
        assert!(off <= share, "{actual}, measured {measured}");
    }

    #[test]
    fn a_downloaded_or_moved_dflash_drafter_takes_no_mtp_block_room() {
        let facts = flash_next();
        let mut notes = Vec::new();
        // The DFlash drafter Ares downloads is not the MTP block: none of its
        // per-token state is booked.
        let options = BTreeMap::from([("drafters".to_owned(), serde_json::json!(["dflash"]))]);
        let inputs = Inputs::from_options(&options, &facts, None, &mut notes);
        assert!(!inputs.model_drafter);
        let parts = formula(&facts, &inputs);
        assert_eq!(
            (
                parts.drafter,
                parts.drafter_per_token,
                parts.drafter_kv_per_token
            ),
            (0.0, 0.0, 0.0)
        );
        assert!(notes.iter().any(|n| n.contains("dflash")), "{notes:?}");
        // A drafter file on a GPU of its own leaves the model's GPU.
        let mut notes = Vec::new();
        let options = BTreeMap::from([
            (
                "drafters".to_owned(),
                serde_json::json!(["/nowhere/dflash.gguf"]),
            ),
            ("draft-device".to_owned(), serde_json::json!("1")),
        ]);
        let inputs = Inputs::from_options(&options, &facts, None, &mut notes);
        assert!(!inputs.model_drafter);
        assert_eq!(
            (inputs.drafter_file_bytes, inputs.drafter_expert_bytes),
            (0, 0)
        );
        assert!(
            notes.iter().any(|n| n.contains("draft-device")),
            "{notes:?}"
        );
        // Beside the head it stays counted.
        let facts = qwen4_35b();
        let mut notes = Vec::new();
        let options = BTreeMap::from([
            ("drafters".to_owned(), serde_json::json!(["mtp"])),
            ("draft-device".to_owned(), serde_json::json!("head")),
        ]);
        let inputs = Inputs::from_options(&options, &facts, None, &mut notes);
        assert!(inputs.model_drafter);
        assert_eq!(inputs.drafter_file_bytes, facts.mtp_bytes);
    }

    #[test]
    fn the_indexer_keys_follow_their_own_format_not_the_kv_format() {
        let facts = qwen4_35b();
        let parts = |kv: &str, keys: &str| {
            let mut inputs = flash_inputs(1_048_576, 32 * GIB);
            inputs.kv = (kv.into(), kv.into());
            inputs.keys = keys.into();
            inputs.model_drafter = true;
            formula(&facts, &inputs)
        };
        let f32_keys = parts("q8", "f32");
        // One key of 128 values per block of 4 tokens, 4 bytes a value.
        let per_token = (facts.indexer_layers * facts.indexer_key_length) as f64;
        assert_eq!(f32_keys.indexer_per_token, per_token);
        // K and V in another format leave the keys as they are.
        assert_eq!(parts("f16", "f32").indexer_per_token, per_token);
        assert_eq!(parts("q4", "f32").indexer_per_token, per_token);
        // f16 keys halve them, the MTP block's too.
        let f16_keys = parts("q8", "f16");
        assert_eq!(f16_keys.indexer_per_token, per_token / 2.0);
        assert_eq!(f16_keys.drafter_per_token, f32_keys.drafter_per_token / 2.0);
        assert_eq!(f16_keys.drafter_kv_per_token, f32_keys.drafter_kv_per_token);
        assert_eq!(f16_keys.kv_per_token, f32_keys.kv_per_token);
    }

    #[test]
    fn the_key_format_is_read_from_the_plan_line() {
        let line = |message: &str| {
            serde_json::json!({ "level": "INFO", "fields": { "message": message } }).to_string()
        };
        let opened = serde_json::json!({ "fields": { "message": "opened the model file", "path": "/m/q.gguf" } }).to_string();
        let load = |plan: &str, end: &str| {
            let mut recorder = LoadRecorder::default();
            assert!(recorder.observe(&opened).is_none());
            assert!(recorder.observe(&line(plan)).is_none());
            // Qwen4-35B-A3B on Ares 37d7152a (2026-12-15).
            assert!(recorder.observe(&line("estimate, device 0: dense weights 2.38 GiB, recurrent state 63.1 MiB, K and V 1.6 MiB per 1000 tokens, step buffers 654.4 MiB; room for expert slots 9.35 GiB, 38.0 % of the 24.61 GiB of experts it owns; of the 14.38 GiB a plan may take")).is_none());
            recorder.observe(end).expect("a load")
        };
        // Ares 31ab584 ends a load with a new message and the same event.
        let started = serde_json::json!({ "level": "INFO", "fields": {
            "message": "weights on the devices and the engine started in 5.0 s (5.3 s since the start); the model takes requests once its load is done",
            "event": "model_loaded", "load_ms": 5000, "since_start_ms": 5300 } })
        .to_string();
        let loaded = line("loaded in 5.0 s (5.3 s since the start)");
        // Ares 31ab584 names the keys' format after V.
        let new = load(
            "plan: K in q8, V in q6, the indexer's pooled keys in f16; the model's MTP block drafts, on the device that holds the output head",
            &started,
        );
        assert_eq!(new.kv, Some(("q8".into(), "q6".into())));
        assert_eq!(new.keys.as_deref(), Some("f16"));
        assert_eq!(new.mtp, Some(true));
        // Earlier builds did not, and kept them in f32.
        let old = load(
            "plan: K in q8, V in q8; the model's MTP block drafts",
            &loaded,
        );
        assert_eq!(old.kv, Some(("q8".into(), "q8".into())));
        assert_eq!(old.keys, None);
        assert_eq!(old.inputs(&qwen4_35b()).keys, "f32");
    }

    #[test]
    fn a_flash_next_load_is_read_from_its_plan_and_calibrates_the_slots() {
        // Ares 192928b's own lines for Flash-Next IQ4_XS (2026-12-03).
        let line = |message: &str| {
            serde_json::json!({ "level": "INFO", "fields": { "message": message } }).to_string()
        };
        let mut recorder = LoadRecorder::default();
        let opened = serde_json::json!({ "fields": { "message": "opened the model file", "path": "/m/fn.gguf" } }).to_string();
        let log = [
            opened,
            line(
                "device 0: NVIDIA GeForce RTX 4080 on CUDA, compute capability 8.9, 14.95 GiB of 15.62 GiB free, memory interface 256 bit at 11201 MHz, PCI 0000:01:00.0 (16.0 GT/s PCIe x16); a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 14.57 GiB",
            ),
            line(
                "steps of up to 512 rows in the parts' own memory, and a prompt read alone layer by layer in steps of up to 32768 rows, its rows kept on VRAM the expert slots lend for the step",
            ),
            line(
                "plan: context of 131072 tokens for all sequences together (as asked; K and V of the first 21376 tokens in VRAM, of the rest in RAM as sequences grow into it, and the indexer's keys of all of it in VRAM), 1025 pages; a request holds at most 131072 tokens; 1 sequence at once (as asked)",
            ),
            line(
                "plan: K in q8, V in q8; the model's MTP block (/m/mtp-q2_0.gguf) drafts, on the device that holds the output head: windows of up to 4 rows a sequence, 8 rows a step, as long as they pay; the n-gram drafter joins",
            ),
            line(
                "estimate, device 0: dense weights 3.73 GiB, recurrent state 225.2 MiB, K and V 2.5 MiB per 1000 tokens, step buffers 513.2 MiB; room for expert slots 7.76 GiB, 16.6 % of the 46.84 GiB of experts it owns; of the 14.38 GiB a plan may take",
            ),
        ];
        for l in &log {
            assert!(recorder.observe(l).is_none());
        }
        let load = recorder
            .observe(&line("loaded in 19.0 s (19.3 s since the start)"))
            .expect("a load");
        assert_eq!(load.context, Some(131_072));
        assert_eq!(load.parallel, Some(1));
        assert_eq!(load.moe_ubatch, Some(512));
        assert_eq!(load.mtp, Some(true));
        let room = load.moe_slot_room.unwrap();
        assert!((room as f64 / GIB as f64 - 7.76).abs() < 0.01);

        // The same settings on a machine with the same budget: the slots
        // fill what Ares planned for them.
        let facts = flash_next();
        let inputs = flash_inputs(131_072, 50 * GIB);
        let parts = formula(&facts, &inputs);
        let may_take = load.plan_may_take.unwrap() / MIB;
        let others = 15995 - 240 - may_take;
        let mut machine = env(vec![rtx4080(others * MIB, 0)], Some("14.8G"));
        machine.host.ram_available = 60 * GIB;
        let rough = estimate_moe(
            Value::Null,
            &facts,
            &inputs,
            &parts,
            &machine,
            None,
            facts.trained_context,
            Vec::new(),
        );
        let measured = estimate_moe(
            Value::Null,
            &facts,
            &inputs,
            &parts,
            &machine,
            Some(&load),
            facts.trained_context,
            Vec::new(),
        );
        assert_eq!(rough.source, "rough");
        assert_eq!(measured.source, "measured");
        // That Ares kept the K and V of the first 21376 tokens and its MTP
        // block's in VRAM; Ares since keeps page 0's alone, so the slots get
        // what Ares planned and the K and V that moved to RAM.
        assert_eq!(load.kv_near_tokens, Some(21_376));
        let moved = parts.kv_per_token * (21_376 - MOE_NEAR_TOKENS) as f64
            + parts.drafter_kv_per_token * 131_072.0;
        let slot = facts.expert_size();
        let slots = measured.experts.as_ref().unwrap().in_vram as f64 / slot;
        let planned = (room as f64 + moved) / slot;
        assert!(
            (slots - planned.floor()).abs() <= 3.0,
            "{slots} slots; Ares planned {:.3} GiB, {:.1} slots with the K and V moved; rough {}",
            room as f64 / GIB as f64,
            planned,
            rough.experts.as_ref().unwrap().in_vram as f64 / slot
        );
        // A shorter context leaves more for the slots; other settings make it rough again.
        let mut shorter = flash_inputs(32_768, 50 * GIB);
        let e = estimate_moe(
            Value::Null,
            &facts,
            &shorter,
            &formula(&facts, &shorter),
            &machine,
            Some(&load),
            facts.trained_context,
            Vec::new(),
        );
        assert_eq!(e.source, "measured");
        assert!(e.experts.as_ref().unwrap().in_vram > measured.experts.as_ref().unwrap().in_vram);
        shorter.parallel = 4;
        let e = estimate_moe(
            Value::Null,
            &facts,
            &shorter,
            &formula(&facts, &shorter),
            &machine,
            Some(&load),
            facts.trained_context,
            Vec::new(),
        );
        assert_eq!(e.source, "rough");
    }

    #[test]
    fn flash_next_context_is_limited_by_ram() {
        // 1.29 GiB of the context is kept in RAM: a 1 GiB budget cannot run it.
        let e = flash_estimate(131_072, GIB);
        assert_eq!(e.status, "over");
        assert!(e.headline.contains("RAM"), "{}", e.headline);
        // The engine's own needs take more than 1 GiB: no context fits.
        assert_eq!(e.context.as_ref().unwrap().max_fit, Some(0));
        // Half a GiB above them holds the K and V of about 40,000 tokens
        // (13.3 kB each with the MTP block's), page 0 in VRAM aside.
        let ram = e.ram.as_ref().unwrap();
        let context_in_ram: u64 = ram
            .segments
            .iter()
            .filter(|s| s.key == "context")
            .map(|s| s.bytes)
            .sum();
        let engine = ram.used - context_in_ram;
        let e = flash_estimate(131_072, engine + GIB / 2);
        let fit = e.context.unwrap().max_fit.unwrap();
        assert!(fit < 131_072 && fit > 30_000, "{fit}");
        assert_eq!(e.status, "over");
    }

    /// Flash-Next on a card with `free_gib` free, nothing else using it.
    fn flash_on_card(free_gib: f64, context: u64, ram: u64) -> Estimate {
        let facts = flash_next();
        let inputs = flash_inputs(context, ram);
        let parts = formula(&facts, &inputs);
        let usable = 16376 - 381;
        let others = usable - (free_gib * 1024.0) as u64;
        let mut machine = env(vec![rtx4080(others * MIB, 0)], None);
        machine.host.ram_available = 60 * GIB;
        estimate_moe(
            Value::Null,
            &facts,
            &inputs,
            &parts,
            &machine,
            None,
            facts.trained_context,
            Vec::new(),
        )
    }

    fn ram_floor(e: &Estimate) -> u64 {
        let ram = e.ram.as_ref().unwrap();
        ram.segments
            .iter()
            .find(|s| s.label == "Expert tier floor")
            .map_or(0, |s| s.bytes)
    }

    #[test]
    fn the_expert_tier_keeps_what_a_step_needs_beyond_vram() {
        // Ares keeps 88 slots a layer (8 rows of 10 experts and 8 free) in
        // VRAM and RAM together. A full 16 GB card holds about half of them in
        // VRAM; a 12 GB card few, so RAM keeps more than 7 GiB of experts the
        // context cannot have. Seen with the UD-IQ3_XXS and UD-Q3_K_XL quants
        // and a 9G budget: 507 "the tier of experts as small as it goes".
        let full = flash_on_card(14.3, 131_072, 32 * GIB);
        let small = flash_on_card(10.8, 131_072, 32 * GIB);
        assert!(ram_floor(&full) < 6 * GIB, "{}", ram_floor(&full));
        assert!(ram_floor(&small) > 7 * GIB, "{}", ram_floor(&small));
        // So 9G does not run it on the 12 GB card, 16G does.
        let tight = flash_on_card(10.8, 131_072, 9 * GIB);
        assert_eq!(tight.status, "over", "{}", tight.headline);
        assert!(tight.headline.contains("RAM"), "{}", tight.headline);
        assert_ne!(flash_on_card(10.8, 131_072, 16 * GIB).status, "over");
    }

    fn measured_inputs() -> Inputs {
        Inputs {
            context: Some(90112),
            parallel: 1,
            kv: ("q8".into(), "q8".into()),
            keys: "f32".into(),
            mtp: true,
            drafter_file_bytes: 0,
            drafter_expert_bytes: 0,
            model_drafter: true,
            dflash: None,
            dflash_form: DraftForm::AsIs,
            draft_rows: 57903,
            ubatch: 512,
            window: 8,
            projector_bytes: 927_607_488,
            image_max_tokens: 1024,
            projector_in_vram: false,
            cache: true,
            ram_limit: Some(16 * GIB),
        }
    }

    #[test]
    fn the_formula_matches_what_ares_measured() {
        let parts = formula(&qwen27b(), &measured_inputs());
        // Ares: weights 9.88 GiB including the MTP block and 92.8 MiB of rows.
        approx(
            (parts.weights + parts.drafter) as u64,
            9.88 * 1024.0 * 0.999,
        );
        approx(parts.recurrent as u64, 149.6);
        approx((parts.kv_per_token * 1000.0) as u64, 34.3);
        // The other formats Ares logged for the same model (2026-11-29).
        for (format, mib_per_1000) in [("q6", 27.0), ("q4", 19.2)] {
            let mut inputs = measured_inputs();
            inputs.kv = (format.into(), format.into());
            approx(
                (formula(&qwen27b(), &inputs).kv_per_token * 1000.0) as u64,
                mib_per_1000,
            );
        }
        approx(parts.images as u64, 190.9);
    }

    #[test]
    fn calibration_reproduces_the_measured_total_and_moves_with_settings() {
        let facts = qwen27b();
        let mut recorder = LoadRecorder::default();
        let load = LOAD.iter().find_map(|l| recorder.observe(l)).unwrap();
        let c = calibrate(&facts, &load, None).unwrap();
        let inputs = measured_inputs();
        let parts = apply(formula(&facts, &inputs), &c);
        let total = parts.weights
            + parts.drafter
            + parts.buffers
            + parts.images
            + parts.recurrent
            + parts.kv_per_token * 90112.0;
        approx(total as u64, 13.53 * 1024.0);

        // Twice the context adds 90112 × 34.3 KiB; q4 roughly halves it.
        let mut longer = inputs.clone();
        longer.context = Some(180_224);
        let more = apply(formula(&facts, &longer), &c);
        approx(
            (more.kv_per_token * 180_224.0 - parts.kv_per_token * 90112.0) as u64,
            34.3 * 90.112,
        );
        let mut smaller = inputs;
        smaller.kv = ("q4".into(), "q4".into());
        let q4 = apply(formula(&facts, &smaller), &c);
        assert!(q4.kv_per_token < parts.kv_per_token * 0.6);
    }

    pub(super) fn env(gpus: Vec<GpuReading>, cap: Option<&str>) -> Environment<'_> {
        Environment {
            gpus: Ok(gpus),
            host: Host {
                ram_total: 64 * GIB,
                ram_available: 40 * GIB,
                ares_ram: 0,
                kernel_reserve: 194 * MIB,
            },
            measured: None,
            devices: Vec::new(),
            vram_cap: cap,
            cap_source: "Settings",
            server_ram_limit: None,
            default_contexts: false,
        }
    }

    pub(super) fn rtx4080(others: u64, ares: u64) -> GpuReading {
        GpuReading {
            index: 0,
            name: "NVIDIA GeForce RTX 4080".into(),
            total: 16376 * MIB,
            reserved: 381 * MIB,
            used: others + ares,
            display_active: true,
            ares_used: ares,
        }
    }

    #[test]
    fn the_budget_follows_ares_rules() {
        // The measured load: 15.62 GiB usable, 1.09 GiB used by others, cap
        // 14.8G: Ares said a plan may take 14.30 GiB; 256 MiB stay unreserved.
        let gpus = vec![rtx4080(1116 * MIB, 0)];
        let (usable, _) = vram_budget(&env(gpus, Some("14.8G"))).unwrap();
        approx(usable, 14.30 * 1024.0 - 256.0 + 1.0);

        // nvidia-smi's `used` leaves out the 381 MiB reserved: 1453 MiB used
        // with no model loaded, and Ares (b1d142c5) said a plan may take
        // 13.97 GiB.
        let reading = GpuReading {
            used: 1453 * MIB,
            ..rtx4080(0, 0)
        };
        let (plan, _) = vram_budget(&env(vec![reading], Some("14.8G"))).unwrap();
        approx(plan, 13.97 * 1024.0 - 256.0);

        // Ares' own memory does not count against it: it would be replaced.
        let gpus = vec![rtx4080(1116 * MIB, 14_000 * MIB)];
        let (same, _) = vram_budget(&env(gpus, Some("14.8G"))).unwrap();
        assert_eq!(same, usable);

        // Without a cap a display keeps a sixteenth of the card.
        let gpus = vec![rtx4080(0, 0)];
        let (uncapped, _) = vram_budget(&env(gpus, None)).unwrap();
        approx(uncapped, 15995.0 - 240.0 - 1023.5 - 256.0);
    }

    #[test]
    fn sizes_and_caps_parse() {
        assert_eq!(parse_size("16G"), Some(16 * GIB));
        assert_eq!(parse_size("512M"), Some(512 * MIB));
        assert_eq!(parse_size("1.5GiB"), Some(GIB * 3 / 2));
        assert_eq!(parse_size("lots"), None);
        assert_eq!(cap_for(Some("0:10G,1:11G"), 1), Some(11 * GIB));
        assert_eq!(cap_for(Some("10G"), 3), Some(10 * GIB));
        assert_eq!(cap_for(Some(""), 0), None);
    }
    /// Facts of the Qwen4-35B-A3B UD-Q4_K_M files (two parts), as Easy-Ares
    /// reads them: the MTP block is layer 40, its experts apart.
    fn qwen4_35b() -> ModelFacts {
        ModelFacts {
            architecture: "qwen4exp".into(),
            name: Some("Qwen4-35B-A3B".into()),
            trained_context: 1_048_576,
            tensor_bytes: 35_173_580_288,
            token_embd_bytes: 349_634_560,
            vocab: 248_320,
            mtp_bytes: 593_886_208,
            mtp_expert_bytes: 553_648_128,
            expert_bytes: 20_149_436_416,
            expert_count: 256,
            experts_used: 8,
            moe_layers: 40,
            ngram_table_bytes: 11_520_258_048,
            indexer_layers: 10,
            indexer_key_length: 128,
            attention_layers: 10,
            mtp_attention_layers: 1,
            kv_heads: 2,
            key_length: 256,
            value_length: 256,
            recurrent_layers: 30,
            recurrent_bytes_per_layer: 2_195_456,
            embedding_length: 2048,
            sliding_layers: 0,
            sliding_window: 0,
            dflash: None,
        }
    }

    /// Facts of the Qwen3.8 Flash-Next UD-IQ3_XXS files (four parts), as
    /// Easy-Ares reads them.
    fn flash_next_iq3() -> ModelFacts {
        ModelFacts {
            architecture: "qwen4exp".into(),
            name: Some("Qwen3.8 Flash Next".into()),
            trained_context: 262_144,
            tensor_bytes: 83_615_413_760,
            token_embd_bytes: 521_472_000,
            vocab: 248_320,
            expert_bytes: 50_292_326_400,
            expert_count: 512,
            experts_used: 10,
            moe_layers: 48,
            embedding_length: 2560,
            ngram_table_bytes: 28_800_138_240,
            indexer_layers: 12,
            indexer_key_length: 128,
            attention_layers: 12,
            kv_heads: 2,
            key_length: 256,
            value_length: 256,
            recurrent_layers: 36,
            recurrent_bytes_per_layer: 3_268_608,
            ..Default::default()
        }
    }

    /// An estimate on an RTX 4080 where Ares said "a plan may take
    /// `may_take_mib`", with `context` tokens, the model's MTP block or no
    /// drafter, and the image projector (weights in RAM) or none.
    fn measured_on_4080(
        facts: &ModelFacts,
        context: u64,
        mtp: bool,
        images: bool,
        may_take_mib: u64,
    ) -> Estimate {
        let inputs = Inputs {
            context: Some(context),
            parallel: 1,
            kv: ("q8".into(), "q8".into()),
            keys: "f32".into(),
            mtp,
            drafter_file_bytes: if mtp { facts.mtp_bytes } else { 0 },
            drafter_expert_bytes: if mtp { facts.mtp_expert_bytes } else { 0 },
            model_drafter: mtp,
            dflash: None,
            dflash_form: DraftForm::AsIs,
            draft_rows: if mtp { 248_320 } else { 0 },
            ubatch: 512,
            window: if mtp { 4 } else { 0 },
            projector_bytes: if images { 899_283_200 } else { 0 },
            image_max_tokens: 1024,
            projector_in_vram: false,
            cache: true,
            ram_limit: Some(36 * GIB),
        };
        let parts = formula(facts, &inputs);
        let others = 15995 - 240 - may_take_mib;
        let mut machine = env(vec![rtx4080(others * MIB, 0)], Some("14.8G"));
        machine.host.ram_available = 60 * GIB;
        estimate_moe(
            Value::Null,
            facts,
            &inputs,
            &parts,
            &machine,
            None,
            facts.trained_context,
            Vec::new(),
        )
    }

    #[test]
    fn mixtures_match_loads_on_ares_e67c0cd() {
        let gib = |g: f64| (g * 1024.0) as u64;
        let slots = |e: &Estimate| {
            let x = e.experts.as_ref().unwrap();
            x.in_vram / x.expert_bytes
        };
        let (q35, fn3) = (qwen4_35b(), flash_next_iq3());
        // Ares e67c0cd on the RTX 4080 under the 14.8G cap (2026-12-06):
        // the model, context, MTP, images, "a plan may take", the slots it
        // made and the VRAM its context took ("the context takes").
        for (facts, context, mtp, images, may_take, measured, context_mib) in [
            (&q35, 90_112, false, true, gib(14.54), 6000, 111.5),
            (&q35, 262_144, false, false, gib(14.53), 5960, 321.5),
            (&q35, 131_072, false, true, gib(14.31), 5960, 161.5),
            (&q35, 131_072, true, true, gib(14.32), 5440, 161.5),
            (&q35, 1_048_576, false, true, gib(14.05), 5120, 1280.0),
            (&fn3, 131_072, false, false, gib(14.34), 4752, 193.8),
        ] {
            let e = measured_on_4080(facts, context, mtp, images, may_take);
            let ctx = e
                .vram
                .as_ref()
                .unwrap()
                .segments
                .iter()
                .find(|s| s.key == "context")
                .unwrap();
            let label = format!("{} layers, {context} tokens, mtp {mtp}", facts.moe_layers);
            // Within 4 % of the slots Ares made and of the VRAM its context took.
            near(slots(&e), measured, 0.04);
            assert!(
                (ctx.bytes as f64 / MIB as f64 / context_mib - 1.0).abs() < 0.04,
                "{label}: context {} MiB, measured {context_mib}",
                ctx.bytes / MIB
            );
            assert_ne!(e.status, "over", "{label}");
        }
    }

    #[test]
    fn a_qwen4_35b_load_on_ares_e67c0cd_calibrates_the_slots() {
        // Ares e67c0cd's own lines for Qwen4-35B-A3B UD-Q4_K_M (2026-12-06):
        // it made 6000 slots of the 11.37 GiB it planned for them.
        let line = |message: &str| {
            serde_json::json!({ "level": "INFO", "fields": { "message": message } }).to_string()
        };
        let mut recorder = LoadRecorder::default();
        let opened = serde_json::json!({ "fields": { "message": "opened the model file", "path": "/m/q35.gguf" } }).to_string();
        let log = [
            opened,
            line(
                "device 0: NVIDIA GeForce RTX 4080 on CUDA, compute capability 8.9, 14.54 GiB of 15.62 GiB free, memory interface 256 bit at 11201 MHz, PCI 0000:01:00.0 (2.5 GT/s PCIe x16); a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 14.54 GiB",
            ),
            line(
                "steps of up to 512 rows in the parts' own memory, and a prompt read alone layer by layer in steps of up to 32768 rows, its rows kept on VRAM the expert slots lend for the step",
            ),
            line(
                "plan: context of 90112 tokens for all sequences together (as asked; K and V in page-locked RAM as the sequences grow into it, the indexer's keys of all of it in VRAM), 705 pages; a request holds at most 90112 tokens; 1 sequence at once (as asked)",
            ),
            line(
                "plan: K in q8, V in q8; no speculation: the model drafts with its MTP block (--drafters mtp), and earlier text alone is not a drafter",
            ),
            line(
                "estimate, device 0: dense weights 2.38 GiB, recurrent state 63.1 MiB, K and V 1.2 MiB per 1000 tokens, step buffers 340.5 MiB; room for expert slots 11.37 GiB, 60.6 % of the 18.77 GiB of experts it owns; of the 14.36 GiB a plan may take",
            ),
        ];
        for l in &log {
            assert!(recorder.observe(l).is_none());
        }
        let load = recorder
            .observe(&line("loaded in 6.1 s (7.7 s since the start)"))
            .expect("a load");
        assert_eq!(load.context, Some(90_112));
        assert_eq!(load.kv_near_tokens, Some(MOE_NEAR_TOKENS));
        assert!(load.missing_lines().is_empty());
        assert_eq!(load.mtp, Some(false));

        // The same settings and budget: the slots fill what Ares planned.
        let facts = qwen4_35b();
        let estimate_with = |m: Option<&MeasuredLoad>, context: u64, ubatch: u64| {
            let inputs = Inputs {
                context: Some(context),
                parallel: 1,
                kv: ("q8".into(), "q8".into()),
                keys: "f32".into(),
                mtp: false,
                drafter_file_bytes: 0,
                drafter_expert_bytes: 0,
                model_drafter: false,
                dflash: None,
                dflash_form: DraftForm::AsIs,
                draft_rows: 0,
                ubatch,
                window: 0,
                projector_bytes: 899_283_200,
                image_max_tokens: 1024,
                projector_in_vram: false,
                cache: true,
                ram_limit: Some(24 * GIB),
            };
            let parts = formula(&facts, &inputs);
            let others = 15995 - 240 - load.plan_may_take.unwrap() / MIB;
            let mut machine = env(vec![rtx4080(others * MIB, 0)], Some("14.8G"));
            machine.host.ram_available = 60 * GIB;
            estimate_moe(
                Value::Null,
                &facts,
                &inputs,
                &parts,
                &machine,
                m,
                facts.trained_context,
                Vec::new(),
            )
        };
        let measured = |m: Option<&MeasuredLoad>, context: u64| estimate_with(m, context, 512);
        let e = measured(Some(&load), 90_112);
        assert_eq!(e.source, "measured");
        // A wider micro-batch borrows its scratch from the slots only while a
        // prompt is read (prometheion/ares#410), so the load still counts and
        // the slots stay. A narrower one keeps smaller buffers.
        let wider = estimate_with(Some(&load), 90_112, 2048);
        assert_eq!(wider.source, "measured");
        assert_eq!(
            wider.experts.as_ref().unwrap().in_vram,
            e.experts.as_ref().unwrap().in_vram
        );
        assert_ne!(estimate_with(Some(&load), 90_112, 256).source, "measured");
        let rough = estimate_with(None, 90_112, 512);
        let rough_wider = estimate_with(None, 90_112, 2048);
        assert_eq!(
            rough_wider.experts.as_ref().unwrap().in_vram,
            rough.experts.as_ref().unwrap().in_vram
        );
        let slot = facts.expert_size();
        let room = load.moe_slot_room.unwrap() as f64;
        let slots = e.experts.as_ref().unwrap().in_vram as f64 / slot;
        assert!((slots - (room / slot).floor()).abs() <= 3.0, "{slots}");
        // Then Ares says which slots it made, and the estimate gives those.
        let made = recorder
            .observe(&line(
                "device 0 (NVIDIA GeForce RTX 4080): Whole of layers 0..40, dense weights 2.38 GiB in 0.4 s, 6000 slots for experts in 11.21 GiB, recurrent state 63.1 MiB per sequence, K and V 1.2 MiB per 1000 tokens, step buffers 340.5 MiB; taken 14.30 GiB, free 212.0 MiB",
            ))
            .expect("the load with its slots");
        assert_eq!(made.moe_slots, Some(6000));
        assert_eq!(made.model_path, load.model_path);
        let count = |m: &MeasuredLoad, context: u64| {
            let e = estimate_with(Some(m), context, 2048);
            assert_eq!(e.source, "measured");
            (e.experts.unwrap().in_vram as f64 / slot).round()
        };
        // The test machine's budget is in whole MiB, a slot off at most.
        assert!((count(&made, 90_112) - 6000.0).abs() <= 1.0);
        // Ares 0.1.1 keeps the first pages of K and V in VRAM that its timing
        // says pay (308 of 1,025 at 131,072 tokens): the panel shows them, and
        // what it adds up stays within what Ares may plan.
        let mut pages = made.clone();
        pages.kv_per_1000 = Some(3_909_312);
        let e = estimate_with(Some(&pages), 90_112, 512);
        let vram = e.vram.as_ref().unwrap();
        assert!(vram.used <= vram.budget.unwrap(), "{vram:?}");
        let keys = (facts.indexer_layers * facts.indexer_key_length) as f64
            * indexer_key_bytes("f32", 4.0)
            * 90_112.0;
        let shown = e.experts.as_ref().unwrap().context_in_vram as f64;
        assert!(
            (shown + keys - 3909.312 * 90_112.0).abs() < MIB as f64,
            "{shown}"
        );
        assert!((count(&pages, 90_112) - 6000.0).abs() <= 1.0);
        // A longer context still takes slots, of the size Ares made.
        let fewer = 6000.0 - count(&made, 1_048_576);
        assert!((600.0..800.0).contains(&fewer), "{fewer} slots fewer");
        // A longer context takes only its indexer keys from the slots.
        let longer = measured(Some(&load), 1_048_576);
        let fewer = slots - longer.experts.as_ref().unwrap().in_vram as f64 / slot;
        let keys = (facts.indexer_layers * facts.indexer_key_length) as f64
            * indexer_key_bytes("f32", 4.0)
            * (1_048_576 - 90_112) as f64;
        assert!(
            (fewer * slot - keys).abs() < 2.0 * slot,
            "{fewer} slots fewer"
        );
    }

    #[test]
    fn without_a_context_a_mixture_takes_what_its_keys_fit() {
        let facts = qwen4_35b();
        let estimate = |cap: &str| {
            let mut inputs = flash_inputs(0, 36 * GIB);
            inputs.context = None;
            inputs.model_drafter = false;
            inputs.drafter_file_bytes = 0;
            inputs.drafter_expert_bytes = 0;
            let parts = formula(&facts, &inputs);
            let mut machine = env(vec![rtx4080(800 * MIB, 0)], Some(cap));
            machine.host.ram_available = 60 * GIB;
            estimate_moe(
                Value::Null,
                &facts,
                &inputs,
                &parts,
                &machine,
                None,
                facts.trained_context,
                Vec::new(),
            )
        };
        // On the 16 GB card the keys of all 1,048,576 tokens fit in half of
        // what is above the slots a step needs: the model's own context.
        let e = estimate("14.8G");
        let context = e.context.as_ref().unwrap();
        assert!(context.chosen_by_ares);
        assert_eq!(context.used, 1_048_576);
        assert_ne!(e.status, "over");
        // Under a 4 GiB cap they do not: what fits, in whole thousands.
        let e = estimate("4G");
        let used = e.context.as_ref().unwrap().used;
        assert!(used < 1_048_576 && used % 1024 == 0, "{used}");
        // Under 3.1 GiB fewer than 8,192 tokens fit, and Ares refuses to
        // choose so short a context.
        let e = estimate("3.1G");
        assert!(e.context.as_ref().unwrap().used < MOE_LEAST_CONTEXT);
        assert_eq!(e.status, "over");
        assert!(e.headline.contains("Set a context"), "{}", e.headline);
    }
}

#[cfg(test)]
mod drafter_size_tests {
    use super::*;
    use crate::gguf::TensorInfo;
    use serde_json::json;

    fn tensor(name: &str, bytes: u64) -> TensorInfo {
        TensorInfo {
            name: name.into(),
            dims: vec![2560, 248_320],
            kind: 0,
            bytes,
        }
    }

    #[test]
    fn a_models_own_mtp_file_counts_only_its_block() {
        // mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf: the block as layer 48, with a
        // copy of the model's embedding that Ares leaves.
        let mut layout = GgufLayout::default();
        for (key, value) in [
            ("general.architecture", json!("qwen4exp")),
            ("qwen4exp.block_count", json!(49)),
            ("qwen4exp.nextn_predict_layers", json!(1)),
        ] {
            layout.metadata.insert(key.into(), value);
        }
        layout.tensors = vec![
            tensor("token_embd.weight", 341 * MIB),
            tensor("blk.48.nextn.eh_proj.weight", 7 * MIB),
            tensor("blk.48.ffn_down_exps.weight", 700 * MIB),
        ];
        let facts = ModelFacts::from_layout(&layout);
        assert_eq!(drafter_bytes(&facts), 707 * MIB);
        // A dense model's own MTP file, with copies of its embedding and head.
        let mut dense = GgufLayout::default();
        for (key, value) in [
            ("general.architecture", json!("qwen35")),
            ("qwen35.block_count", json!(65)),
            ("qwen35.nextn_predict_layers", json!(1)),
        ] {
            dense.metadata.insert(key.into(), value);
        }
        dense.tensors = vec![
            tensor("token_embd.weight", 341 * MIB),
            tensor("output.weight", 341 * MIB),
            tensor("blk.64.nextn.eh_proj.weight", 7 * MIB),
            tensor("blk.64.ffn_down.weight", 90 * MIB),
        ];
        assert_eq!(drafter_bytes(&ModelFacts::from_layout(&dense)), 97 * MIB);
        // Strata's packed file (qwen4exp-mtp) is the block alone: all of it.
        let mut packed = GgufLayout::default();
        packed
            .metadata
            .insert("general.architecture".into(), json!("qwen4exp-mtp"));
        packed.tensors = vec![tensor("mtp.fc_embedding.weight", 12 * MIB)];
        assert_eq!(drafter_bytes(&ModelFacts::from_layout(&packed)), 12 * MIB);
    }

    #[test]
    fn a_mixtures_own_mtp_block_keeps_its_experts_apart() {
        // Qwen4-35B-A3B carries its MTP block as layer 40 of 41: its experts
        // are the drafter's, not a 41st layer of the model's.
        let mut layout = GgufLayout::default();
        for (key, value) in [
            ("general.architecture", json!("qwen4exp")),
            ("qwen4exp.block_count", json!(41)),
            ("qwen4exp.nextn_predict_layers", json!(1)),
            ("qwen4exp.embedding_length", json!(2048)),
        ] {
            layout.metadata.insert(key.into(), value);
        }
        layout.tensors = vec![
            tensor("blk.0.ffn_down_exps.weight", 200 * MIB),
            tensor("blk.0.ffn_gate_up_exps.weight", 300 * MIB),
            tensor("blk.39.ffn_down_exps.weight", 200 * MIB),
            tensor("blk.40.ffn_down_exps.weight", 180 * MIB),
            tensor("blk.40.nextn.eh_proj.weight", 8 * MIB),
        ];
        let facts = ModelFacts::from_layout(&layout);
        assert_eq!(facts.expert_bytes, 700 * MIB);
        assert_eq!(facts.moe_layers, 2);
        assert_eq!(facts.mtp_expert_bytes, 180 * MIB);
        assert_eq!(facts.mtp_bytes, 188 * MIB);
        assert_eq!(facts.embedding_length, 2048);
        // Drafting with it puts the block, its experts in their own slots,
        // beside the model.
        let mut notes = Vec::new();
        let options = BTreeMap::from([("drafters".to_owned(), json!(["mtp"]))]);
        let inputs = Inputs::from_options(&options, &facts, None, &mut notes);
        assert!(inputs.model_drafter && inputs.mtp);
        assert_eq!(inputs.drafter_file_bytes, 188 * MIB);
        assert_eq!(inputs.drafter_expert_bytes, 180 * MIB);
        // Without drafters named, a mixture does not draft.
        let inputs = Inputs::from_options(&BTreeMap::new(), &facts, None, &mut notes);
        assert!(!inputs.model_drafter);
    }
}

/// A DFlash drafter that does not fit as it is: Ares loads it written in
/// fewer bits. Built from a real load of Muse Glimmer 1.5 30B UD-IQ3_M with
/// `dflash-Muse-Glimmer-1.5-30B-Q4_K_M.gguf` on an RTX 4080 (Ares b1d142c5,
/// 2026-12-19).
#[cfg(test)]
pub(crate) mod dflash_tests {
    use super::tests::{approx, env, muse_glimmer, rtx4080};
    use super::*;
    use crate::gguf::TensorInfo;
    use serde_json::json;

    /// The drafter file's header as `easy-ares model-info` reads it: five
    /// layers of Q4_K matrices, its convolutions and selector in BF16.
    pub(crate) fn muse_dflash_layout() -> GgufLayout {
        let mut layout = GgufLayout::default();
        for (key, value) in [
            ("block_count", 5),
            ("embedding_length", 6656),
            ("feed_forward_length", 19968),
            ("attention.head_count", 32),
            ("attention.head_count_kv", 8),
            ("attention.key_length", 128),
            ("attention.value_length", 128),
            ("attention.sliding_window", 2048),
            ("block_size", 16),
            ("conv_kernel_size", 2),
            ("conv_group_size", 16),
            ("selector_rank", 256),
            ("selector_top_k", 16),
        ] {
            layout
                .metadata
                .insert(format!("dflash.{key}"), json!(value));
        }
        layout
            .metadata
            .insert("general.architecture".into(), json!("dflash"));
        layout
            .int_arrays
            .insert("dflash.target_layers".into(), vec![1, 12, 23, 34, 45]);
        let tensor = |name: String, dims: &[u64], kind: u32| {
            let (values, bytes) = ggml_block(kind).unwrap();
            TensorInfo {
                bytes: dims.iter().product::<u64>() / values * bytes,
                name,
                dims: dims.to_vec(),
                kind,
            }
        };
        let (f32, q4_k, bf16) = (0, 12, 30);
        for layer in 0..5 {
            for (name, dims, kind) in [
                ("attn_conv_base", &[6656, 2, 2][..], f32),
                ("attn_conv_proj.weight", &[6656, 1664], bf16),
                ("attn_k.weight", &[6656, 1024], q4_k),
                ("attn_k_norm.weight", &[128], f32),
                ("attn_norm.weight", &[6656], f32),
                ("attn_output.weight", &[4096, 6656], q4_k),
                ("attn_q.weight", &[6656, 4096], q4_k),
                ("attn_q_norm.weight", &[128], f32),
                ("attn_v.weight", &[6656, 1024], q4_k),
                ("ffn_conv_base", &[6656, 2, 2], f32),
                ("ffn_conv_proj.weight", &[6656, 1664], bf16),
                ("ffn_down.weight", &[19968, 6656], q4_k),
                ("ffn_gate.weight", &[6656, 19968], q4_k),
                ("ffn_norm.weight", &[6656], f32),
                ("ffn_up.weight", &[6656, 19968], q4_k),
            ] {
                layout
                    .tensors
                    .push(tensor(format!("blk.{layer}.{name}"), dims, kind));
            }
        }
        for (name, dims, kind) in [
            ("enc.output_norm.weight", &[6656][..], f32),
            ("fc.weight", &[33280, 6656], q4_k),
            ("output_norm.weight", &[6656], f32),
            ("selector_hidden.weight", &[6656, 256], bf16),
            ("selector_predecessor.weight", &[256, 202_048], bf16),
            ("selector_successor.weight", &[256, 202_048], bf16),
        ] {
            layout.tensors.push(tensor(name.into(), dims, kind));
        }
        layout
    }

    fn muse_dflash() -> DflashShape {
        DflashShape::from_layout(&muse_dflash_layout()).unwrap()
    }

    /// One request, Ares' default step and windows, the model's vocabulary.
    const SETUP: DflashSetup = DflashSetup {
        slots: 1,
        max_rows: 512,
        window_rows: 8,
        head_rows: 202_048,
    };

    #[test]
    fn the_forms_ares_writes_of_a_dflash_drafter_have_their_real_sizes() {
        let shape = muse_dflash();
        assert_eq!((shape.layers, shape.width, shape.taps), (5, 6656, 5));
        // 1.74 GiB as the file holds it.
        approx(shape.as_is, 1784.2);
        // The tensors of the files Ares wrote in its models folder
        // (`…-q4.gguf`, `…-q2.gguf`), to the byte.
        assert_eq!(shape.q4, 1_668_488_192);
        assert_eq!(shape.q2, 1_069_448_192);
        assert_eq!(shape.fallbacks(), [DraftForm::Q4, DraftForm::Q2]);
        // Ares b85c4346's ledger with the Q4 copy: "dflash drafter: weights
        // 1.55 GiB; dflash drafter: keys and values of the last window 40.3
        // MiB; dflash drafter: scratch 145.5 MiB; dflash drafter: step
        // records 421.2 KiB".
        let q4 = shape.bytes(DraftForm::Q4, SETUP);
        assert!((q4.weights as f64 / GIB as f64 - 1.55).abs() < 0.005);
        let q2 = shape.bytes(DraftForm::Q2, SETUP);
        approx(q2.weights, 1019.9);
        assert_eq!(
            (q2.ring, q2.scratch, q2.records),
            (q4.ring, q4.scratch, q4.records)
        );
        approx(q2.ring, 40.3);
        approx(q2.scratch, 145.5);
        assert!((q2.records as f64 / 1024.0 - 421.2).abs() < 0.1);
        // Ares said the model takes 14.21 GiB with the drafter as it is: the
        // plan without it and with the drafter's plan apart.
        let plan = |form| {
            (shape.bytes(form, SETUP).total() + shape.plan_extra(form, SETUP)) as f64 / GIB as f64
        };
        assert!((14.21 - plan(DraftForm::AsIs) - 12.24).abs() < 0.01);
        // A second request adds its ring and its share of the scratch.
        let two = DflashSetup {
            slots: 2,
            window_rows: 16,
            ..SETUP
        };
        assert!(shape.bytes(DraftForm::Q2, two).ring == 2 * q2.ring);
        assert!(shape.bytes(DraftForm::Q2, two).scratch > q2.scratch);
        // A form not a tenth smaller than the one before is not written.
        let mut q4_already = muse_dflash_layout();
        for tensor in &mut q4_already.tensors {
            if tensor.kind == 30 {
                tensor.kind = 12;
            }
        }
        let shape = DflashShape::from_layout(&q4_already).unwrap();
        assert_eq!(shape.q4, 0);
        assert_eq!(shape.fallbacks(), [DraftForm::Q2]);
    }

    /// The model file (with no data) and the drafter beside it, whose facts
    /// are those of the real drafter file.
    fn model_and_drafter(dir: &Path) -> (PathBuf, BTreeMap<String, Value>) {
        let model = dir.join("Muse-Glimmer-1.5-30B-UD-IQ3_M.gguf");
        std::fs::write(&model, b"GGUF").unwrap();
        let drafter = dir.join("dflash-Muse-Glimmer-1.5-30B-Q4_K_M.gguf");
        std::fs::write(&drafter, b"GGUF").unwrap();
        remember_facts(&drafter, ModelFacts::from_layout(&muse_dflash_layout()));
        let options = BTreeMap::from([
            ("kv".to_owned(), json!("q8")),
            ("parallel".to_owned(), json!(1)),
            ("drafters".to_owned(), json!([drafter.to_string_lossy()])),
        ]);
        (model, options)
    }

    fn opened(model: &Path) -> String {
        format!(
            r#"{{"fields":{{"message":"opened the model file","path":"{}"}}}}"#,
            model.display()
        )
    }

    /// Muse Glimmer's load without a drafter (as in
    /// `a_measured_load_gives_the_context_ares_chooses`).
    fn load_without_drafter(model: &Path) -> MeasuredLoad {
        let opened = opened(model);
        let lines = [
            opened.as_str(),
            r#"{"fields":{"message":"device 0: NVIDIA GeForce RTX 4080 on CUDA, Ada (8.9, RTX 40), 13.93 GiB of 15.62 GiB free, memory interface 256 bit at 11201 MHz; a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 13.93 GiB"}}"#,
            r#"{"fields":{"message":"plan: context of 219136 tokens for all sequences together, 1713 pages; a request holds at most 219136 tokens; 1 sequence at once (as asked)"}}"#,
            r#"{"fields":{"message":"plan: K in q8, V in q8; no model drafter (the file has no MTP block): no speculation"}}"#,
            r#"{"fields":{"message":"estimate, device 0: weights 11.71 GiB, step scratch and small buffers 474.6 MiB, recurrent state 54.4 MiB per sequence, K and V 6.7 MiB per 1000 tokens; with this plan 13.68 GiB of the 13.93 GiB a plan may take"}}"#,
            r#"{"fields":{"message":"device 0 (NVIDIA GeForce RTX 4080): weights 11.72 GiB in 1.5 s, recurrent state 54.4 MiB (54.4 MiB per sequence), K and V 1.44 GiB (6.7 MiB per 1000 tokens), step scratch 242.5 MiB, everything else 46.9 MiB; taken 13.50 GiB, free 436.4 MiB"}}"#,
        ];
        let mut recorder = LoadRecorder::default();
        lines
            .iter()
            .find_map(|line| recorder.observe(line))
            .unwrap()
    }

    /// The load with the drafter in Q4, as Ares b85c4346 wrote it for
    /// Muse-Glimmer IQ3_M with the drafter as it is on an RTX 4080
    /// (2026-12-19): 14,336 tokens, 14.12 GiB planned of the 14.37 GiB a plan
    /// may take, taken 13.91 GiB.
    fn drafter_lines(model: &Path) -> Vec<String> {
        vec![
            opened(model),
            r#"{"fields":{"message":"device 0: NVIDIA GeForce RTX 4080 on CUDA, Ada (8.9, RTX 40), 14.37 GiB of 15.62 GiB free, memory interface 256 bit at 11201 MHz; a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 14.37 GiB"}}"#.into(),
            r#"{"fields":{"message":"plan: context of 14336 tokens for all sequences together, 112 pages; a request holds at most 14336 tokens; 1 sequence at once (as asked)"}}"#.into(),
            r#"{"fields":{"message":"plan: K in q8, V in q8; drafts from the DFlash drafter on device 0 (the 202048 tokens whose head rows are there) and from earlier text, windows of up to 8 rows; whose drafts and how many are chosen for every step from the price of a step, measured at load, and the acceptance, measured while running"}}"#.into(),
            r#"{"fields":{"message":"estimate, device 0: weights 11.71 GiB, step scratch and small buffers 2.20 GiB, recurrent state 54.4 MiB per sequence, K and V 6.7 MiB per 1000 tokens; with this plan 14.12 GiB of the 14.37 GiB a plan may take"}}"#.into(),
            r#"{"fields":{"message":"device 0 (NVIDIA GeForce RTX 4080): weights 11.72 GiB in 1.5 s, token embedding 721.4 MiB in page-locked RAM (723.3 MiB locked, with the rows of a step; no rows on the device; 1.8 MiB of the step scratch for the rows the host stages), state 54.4 MiB (54.4 MiB per sequence, of which sliding-window rings 54.4 MiB), K and V 97.6 MiB (6.7 MiB per 1000 tokens), exact K/V entries 0 B, step scratch 255.1 MiB, inputs kept for draft windows 0 B, MTP block buffers 0 B, everything else 1.80 GiB; taken 13.91 GiB, free 466.3 MiB"}}"#.into(),
            r#"{"fields":{"message":"device 0: the ledger holds 13.85 GiB in 14 reservations: step record (device copy) 759.5 KiB; page tables 448 B; state pages 97.6 MiB; muse-glimmer weights 11.72 GiB; muse-glimmer sliding-window layers: page table 448 B; muse-glimmer sliding-window rings 54.4 MiB; muse-glimmer step scratch 255.1 MiB; muse-glimmer recurrent state 64 B; muse-glimmer group records 64 B; muse-glimmer attention plans 384.4 KiB; dflash drafter: weights 1.55 GiB; dflash drafter: keys and values of the last window 40.3 MiB; dflash drafter: scratch 145.5 MiB; dflash drafter: step records 421.2 KiB; 61.0 MiB of what the device took are in no reservation (the sampler's buffers, allocation granularity)"}}"#.into(),
            r#"{"fields":{"message":"device 0: the model without K and V took 13.82 GiB (estimated 14.02 GiB); a plan may take 210.3 MiB more beyond the 256.0 MiB left unreserved, room for about 31104 more tokens of context"}}"#.into(),
        ]
    }

    #[test]
    fn the_recorder_keeps_the_dflash_drafters_reservations() {
        let dir = tempfile::tempdir().unwrap();
        let (model, _) = model_and_drafter(dir.path());
        let mut recorder = LoadRecorder::default();
        let lines = drafter_lines(&model);
        let mut got = Vec::new();
        for (at, line) in lines.iter().enumerate() {
            if let Some(load) = recorder.observe(line) {
                got.push((at, load));
            }
        }
        // Once, at the ledger's line after the device's account.
        assert_eq!(got.len(), 1);
        let (at, load) = got.pop().unwrap();
        assert_eq!(at, 6);
        assert!(load.dflash);
        assert_eq!(load.mtp, Some(false));
        assert_eq!((load.draft_rows, load.window), (Some(202_048), Some(8)));
        assert_eq!(load.weights, Some(12_584_254_177));
        assert_eq!(load.taken, Some(14_935_748_771));
        assert_eq!(load.planned, Some(15_161_234_554));
        // The new wording of the state ("state … (… per sequence, of which …)").
        approx(load.recurrent_per_sequence.unwrap(), 54.4);
        let ledger = load.dflash_ledger.unwrap();
        assert_eq!(ledger.weights, 1_664_299_827);
        approx(ledger.ring, 40.3);
        approx(ledger.scratch, 145.5);
        assert_eq!(ledger.records, (421.2 * 1024.0) as u64);

        // Without the ledger's line the load is still kept, at the next line.
        let mut recorder = LoadRecorder::default();
        let mut skipped = lines.clone();
        skipped.remove(6);
        let load = skipped
            .iter()
            .find_map(|line| recorder.observe(line))
            .unwrap();
        assert!(load.dflash && load.dflash_ledger.is_none());
        // It calibrates nothing: the drafter would pass for step buffers.
        assert!(calibrate(&muse_glimmer(), &load, None).is_none());
    }

    /// The card as Ares found it at the load with the drafter: a plan may
    /// take 13.91 GiB (60 MiB less than the load without one).
    fn card() -> GpuReading {
        GpuReading {
            used: 1514 * MIB,
            ..rtx4080(0, 0)
        }
    }

    fn drafter_segment(e: &Estimate) -> &Segment {
        let vram = e.vram.as_ref().unwrap();
        vram.segments.iter().find(|s| s.key == "drafter").unwrap()
    }

    #[test]
    fn a_drafter_that_fits_only_in_q2_is_counted_in_q2() {
        let dir = tempfile::tempdir().unwrap();
        let (model, options) = model_and_drafter(dir.path());
        let mut machine = env(vec![card()], Some("14.8G"));
        machine.measured = Some(load_without_drafter(&model));
        let (plan, _) = vram_budget(&machine).unwrap();
        approx(plan, 13.91 * 1024.0 - 256.0);
        let e = estimate_facts(&model, &muse_glimmer(), &options, None, &machine);
        assert_eq!(e.source, "measured");
        // It loads, with the drafter in Q2 and a note on why.
        assert_ne!(e.status, "over", "{}", e.headline);
        let drafter = drafter_segment(&e);
        assert!(drafter.detail.contains("in Q2"), "{}", drafter.detail);
        // Its ledger: 1019.9 (the Q2 copy of Ares b85c4346, its selector and
        // convolutions in Q8_0) + 40.3 + 145.5 MiB + 421.2 KiB.
        approx(drafter.bytes, 1206.1);
        assert!(
            e.notes
                .iter()
                .any(|n| n.contains("does not fit") && n.contains("in Q2")),
            "{:?}",
            e.notes
        );
        // Ares b1d142c5 chose 53,248 tokens with its older Q2 copy (868.7
        // MiB), its plan filling the room to the byte (13.66 of 13.91 GiB).
        // The Q2 copy of b85c4346 takes 151.2 MiB more: 22,567 tokens of K
        // and V at 6.7 MiB per 1000, so about 30,680, in steps of 1,024.
        let context = e.context.unwrap();
        assert!(context.chosen_by_ares);
        assert!(
            (29_656..=30_720).contains(&context.used),
            "{} tokens",
            context.used
        );
    }

    #[test]
    fn a_load_with_the_drafter_calibrates_it() {
        let dir = tempfile::tempdir().unwrap();
        let (model, options) = model_and_drafter(dir.path());
        let mut recorder = LoadRecorder::default();
        let load = drafter_lines(&model)
            .iter()
            .find_map(|line| recorder.observe(line))
            .unwrap();
        let facts = muse_glimmer();
        let shape = muse_dflash();
        let c = calibrate(&facts, &load, Some(&shape)).unwrap();
        // The ledger is the formula's, to the rounding of the log (the
        // weights in GiB with two decimals: 5 MiB).
        assert!(c.drafter.abs() < 0.005 * GIB as f64, "{}", c.drafter);
        // The model's step buffers keep none of the drafter.
        let without = calibrate(&facts, &load_without_drafter(&model), None).unwrap();
        assert!(
            (c.buffers - without.buffers).abs() < 64.0 * MIB as f64,
            "{} against {}",
            c.buffers / MIB as f64,
            without.buffers / MIB as f64
        );
        // The plan's margin is the model's: Ares' plan for the drafter apart.
        let margin = c.margin.unwrap() / MIB as f64;
        assert!((margin - 184.0).abs() < 32.0, "{margin} MiB");

        // The card as that load found it: a plan may take 14.37 GiB.
        let reading = GpuReading {
            used: 1043 * MIB,
            ..rtx4080(0, 0)
        };
        let (plan, _) = vram_budget(&env(vec![reading.clone()], Some("14.8G"))).unwrap();
        approx(plan, 14.37 * 1024.0 - 256.0);
        let mut machine = env(vec![reading], Some("14.8G"));
        machine.measured = Some(load);
        let e = estimate_facts(&model, &facts, &options, None, &machine);
        assert_eq!(e.source, "measured");
        assert!(drafter_segment(&e).detail.contains("in Q4"));
        let used = e.context.unwrap().used;
        // Ares chose 14,336 tokens; the log's two decimals leave the
        // estimate at most a step of 1,024 tokens below.
        assert!((13_312..=14_336).contains(&used), "{used} tokens");
        // Without the drafter, the same calibration gives the context of
        // the load without one.
        let mut plain = options.clone();
        plain.remove("drafters");
        let reading = GpuReading {
            used: 1453 * MIB,
            ..rtx4080(0, 0)
        };
        let mut machine = env(vec![reading], Some("14.8G"));
        machine.measured = Some(recorder_load(&model));
        let e = estimate_facts(&model, &facts, &plain, None, &machine);
        assert!(
            e.vram
                .as_ref()
                .unwrap()
                .segments
                .iter()
                .all(|s| s.key != "drafter")
        );
        let used = e.context.unwrap().used;
        assert!(
            (used as f64 / 225_280.0 - 1.0).abs() < 0.02,
            "{used} tokens"
        );
    }

    fn recorder_load(model: &Path) -> MeasuredLoad {
        let mut recorder = LoadRecorder::default();
        drafter_lines(model)
            .iter()
            .find_map(|line| recorder.observe(line))
            .unwrap()
    }

    #[test]
    fn a_drafter_ares_has_room_for_is_counted_as_it_is_and_one_it_has_none_for_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let (model, options) = model_and_drafter(dir.path());
        // A 24 GB card: room for the drafter as it is, and no note.
        let big = GpuReading {
            total: 24_564 * MIB,
            ..rtx4080(0, 0)
        };
        let mut machine = env(vec![big], None);
        machine.measured = Some(load_without_drafter(&model));
        let e = estimate_facts(&model, &muse_glimmer(), &options, None, &machine);
        assert!(drafter_segment(&e).detail.contains("as it is"));
        approx(drafter_segment(&e).bytes, 1784.2 + 40.3 + 145.5 + 0.4);
        assert!(
            !e.notes.iter().any(|n| n.contains("DFlash")),
            "{:?}",
            e.notes
        );

        // A cap that leaves no room for any form: the model alone.
        let mut machine = env(vec![card()], Some("12.9G"));
        machine.measured = Some(load_without_drafter(&model));
        let e = estimate_facts(&model, &muse_glimmer(), &options, None, &machine);
        assert!(
            e.vram
                .as_ref()
                .unwrap()
                .segments
                .iter()
                .all(|s| s.key != "drafter")
        );
        assert!(
            e.notes.iter().any(|n| n.contains("without it")),
            "{:?}",
            e.notes
        );

        // A named context the drafter in Q2 leaves no room for: Q4 does not
        // fit either, and nothing of it is loaded.
        let mut long = options.clone();
        long.insert("context".into(), json!(131_072));
        let mut machine = env(vec![card()], Some("14.8G"));
        machine.measured = Some(load_without_drafter(&model));
        let e = estimate_facts(&model, &muse_glimmer(), &long, None, &machine);
        assert!(
            e.vram
                .as_ref()
                .unwrap()
                .segments
                .iter()
                .all(|s| s.key != "drafter")
        );
        assert!(
            e.notes
                .iter()
                .any(|n| n.contains("beside the model and its context")),
            "{:?}",
            e.notes
        );
    }
}
