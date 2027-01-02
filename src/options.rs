use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// A key of a model's section in the preset file.
    Model,
    /// A key that a preset file refuses: it belongs to the server.
    Server,
    /// A key that exists only in a preset file.
    Preset,
    /// An Easy-Ares addition, not passed to Ares.
    Easy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Text,
    Number,
    Float,
    Toggle,
    Select,
    Size,
    Path,
    List,
    ChatVar,
    Json,
}

#[derive(Debug, Clone, Serialize)]
pub struct OptionSpec {
    pub key: &'static str,
    pub flag: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    pub scope: Scope,
    pub control: Control,
    pub default: &'static str,
    pub summary: &'static str,
    pub help: &'static str,
    pub choices: &'static [&'static str],
    pub secret: bool,
    pub advanced: bool,
    pub restart: &'static str,
}

macro_rules! opt {
    (
        $key:literal, $flag:literal, $label:literal, $group:literal, $scope:ident, $control:ident,
        $default:literal, $summary:literal, $help:literal
    ) => {
        OptionSpec {
            key: $key,
            flag: $flag,
            label: $label,
            group: $group,
            scope: Scope::$scope,
            control: Control::$control,
            default: $default,
            summary: $summary,
            help: $help,
            choices: &[],
            secret: false,
            advanced: advanced_by_default(Scope::$scope),
            restart: restart_for(Scope::$scope),
        }
    };
}

const fn restart_for(scope: Scope) -> &'static str {
    match scope {
        Scope::Model | Scope::Preset => "model load",
        Scope::Server => "Ares restart",
        Scope::Easy => "immediate",
    }
}

macro_rules! select {
    (
        $key:literal, $flag:literal, $label:literal, $group:literal, $scope:ident,
        $default:literal, $summary:literal, $help:literal, [$($choice:literal),+ $(,)?]
    ) => {
        OptionSpec {
            choices: &[$($choice),+],
            ..opt!($key, $flag, $label, $group, $scope, Select, $default, $summary, $help)
        }
    };
}

macro_rules! secret {
    ($spec:expr) => {
        OptionSpec {
            secret: true,
            ..$spec
        }
    };
}

/// Configuration options are advanced unless marked `basic!`: most are best
/// left at the Ares default, and the dashboard hides them until asked. A new
/// option added for a future Ares build therefore starts out hidden too.
/// Server options live in Settings and are never hidden.
const fn advanced_by_default(scope: Scope) -> bool {
    !matches!(scope, Scope::Server)
}

/// An option most users set: shown in the configuration editor by default.
macro_rules! basic {
    ($spec:expr) => {
        OptionSpec {
            advanced: false,
            ..$spec
        }
    };
}

// Text rules for this table, which the dashboard shows as written:
// - label: a short name in plain words.
// - summary: one sentence on what the setting does, the first line of the
//   tooltip (and under the label on the Settings page).
// - help: when to change it, units, limits and side effects, in the tooltip.
// - default: what Ares does when the setting is left empty, in plain words.
// Facts follow the Ares option reference (`docs/user/options.md` in Ares).
pub static OPTIONS: &[OptionSpec] = &[
    // Identity and preset-only keys.
    basic!(opt!(
        "model",
        "--model",
        "Model file",
        "Identity",
        Preset,
        Path,
        "required",
        "The GGUF model file this configuration serves.",
        "For a model split into several files, choose any one of its parts."
    )),
    opt!(
        "aliases",
        "aliases",
        "Aliases",
        "Identity",
        Preset,
        List,
        "none",
        "Other names clients can use to request this model.",
        "Separate names with commas, for example default, qwen. A name may not be used by another configuration."
    ),
    opt!(
        "load-on-startup",
        "load-on-startup",
        "Load on startup",
        "Identity",
        Preset,
        Toggle,
        "off",
        "Load the model as soon as Ares starts, instead of at its first request.",
        "Saves the first request from waiting for the load, which can take tens of seconds, at the cost of holding memory from the start."
    ),
    opt!(
        "idle-unload",
        "idle-unload",
        "Unload when idle",
        "Identity",
        Preset,
        Text,
        "10m",
        "Unload the model after it has gone this many minutes without a request.",
        "Unloading frees the model's VRAM and RAM for other programs and models; the next request loads it again, which takes a few seconds to a minute. A new configuration starts at 10 minutes; Never keeps it loaded until Ares stops."
    ),
    // GPU placement.
    opt!(
        "devices",
        "--devices",
        "GPUs",
        "GPU placement",
        Model,
        List,
        "all GPUs",
        "Which GPUs to use, by the driver's number or by name.",
        "A comma-separated list of numbers (0,1) or of names (CUDA0,CUDA1, Vulkan0, or ROCm0 for an AMD card through HIP). A GPU this Ares build cannot run on is skipped."
    ),
    select!(
        "split",
        "--split",
        "Multi-GPU split",
        "GPU placement",
        Model,
        "Ares decides",
        "How the model is spread across several GPUs.",
        "single: one GPU holds the whole model. tensor: each GPU holds a slice of every layer. layer: each GPU holds a range of layers. By default Ares uses one GPU when the model and its context fit, and otherwise splits it.",
        ["", "single", "tensor", "layer"]
    ),
    opt!(
        "shares",
        "--shares",
        "GPU shares",
        "GPU placement",
        Model,
        List,
        "by each GPU's measured speed",
        "How much of the model each GPU takes when it is split.",
        "Fractions in GPU order, for example 0.625,0.375. By default each GPU's share follows its speed, measured at load, reduced where its memory is too small. Mixtures of experts (Flash-Next, Qwen4-35B-A3B) take shares only with the layer split, as shares of the layers; without them they measure a few splits at load."
    ),
    // Context and parallel requests.
    basic!(opt!(
        "context",
        "--context",
        "Context length",
        "Context and parallel requests",
        Model,
        Number,
        "the model's own or Ares' default for it, as far as memory allows",
        "Total tokens of context, shared by all parallel requests.",
        "One request can use at most this, or the model's own limit if that is smaller. For a dense model such as the 27B the context must fit in VRAM or the load fails; Flash-Next, the Qwen4 models and Mistral 5 Nano keep what does not fit in RAM. Left empty, Ares 0.2 and newer take at most 262,144 tokens for Qwen4-35B-A3B and Muse Glimmer 1.5 (more with more than 4 parallel requests set)."
    )),
    basic!(opt!(
        "parallel",
        "--parallel",
        "Parallel requests",
        "Context and parallel requests",
        Model,
        Number,
        "4",
        "How many requests run at the same time; further requests wait.",
        "Each one needs extra VRAM for its state, so fewer leaves more room for context. 1 suits a single user. At least 1; a mixture of experts allows at most 8."
    )),
    basic!(select!(
        "kv",
        "--kv",
        "Context precision",
        "Context and parallel requests",
        Model,
        "q8",
        "How precisely the context (the K/V cache) is stored.",
        "f16 is exact. q8 down to q4 use fewer bits, so more context fits in the same memory, with a small loss of accuracy at each step down.",
        ["", "f16", "q8", "q7", "q6", "q5", "q4"]
    )),
    // Memory and prompt cache.
    opt!(
        "ram",
        "--ram",
        "RAM budget",
        "Memory and prompt cache",
        Model,
        Size,
        "what other models leave",
        "This model's share of the RAM limit in Settings.",
        "A size such as 16G or 512M. RAM holds the experts of a mixture-of-experts model that do not fit in VRAM, and the prompt cache in memory. Without a value the model takes whatever the other loaded models leave."
    ),
    opt!(
        "cache",
        "--cache",
        "Prompt cache folder",
        "Memory and prompt cache",
        Model,
        Path,
        "none (nothing is saved)",
        "A folder where Ares saves processed prompts so they can be reused.",
        "Lets a long conversation continue without being processed again after it left memory, after the model was unloaded, or after Ares restarted. Ares recommends it for agents and long conversations. Prompts of 2048 tokens or more are saved. Stopping Ares or switching models can take up to two minutes longer for each model, while the rest is saved. Several models can share one folder."
    ),
    opt!(
        "cache-size",
        "--cache-size",
        "Prompt cache size",
        "Memory and prompt cache",
        Model,
        Size,
        "32G",
        "The most disk space the prompt cache folder may use.",
        "At least 1G. When it is full, the least recently used prompts are removed first."
    ),
    opt!(
        "cache-write-budget",
        "--cache-write-budget",
        "Daily cache writes",
        "Memory and prompt cache",
        Model,
        Size,
        "no limit",
        "The most the prompt cache may write to disk in one day, to spare an SSD that wears.",
        "At least 1G, such as 20G. The day counts what every model wrote to the prompt cache folder, across unloads and restarts. Once the budget is used, new prompts stay only in RAM until the oldest write is a day old; prompts already on disk are still read."
    ),
    // Ares has only a server-wide --vram, so this takes effect by restarting
    // Ares when the configuration is activated.
    OptionSpec {
        restart: "Ares restart",
        ..opt!(
            "exclusive_vram",
            "exclusive-vram",
            "Exclusive VRAM limit",
            "Memory and prompt cache",
            Easy,
            Size,
            "none (server limit)",
            "Run this configuration on its own, with its own VRAM limit.",
            "Ares has one VRAM limit for the whole server. With a value here, activating this configuration unloads every other model and restarts Ares with this limit. Leave it empty to use the limit in Settings."
        )
    },
    // Speculative decoding and batching.
    opt!(
        "drafters",
        "--drafters",
        "Drafters",
        "Speculative decoding and batching",
        Model,
        List,
        "Ares decides",
        "Draft models that guess ahead so replies are generated faster.",
        "mtp uses the MTP block built into the model file; dflash uses the model's own DFlash2 drafter, which Ares downloads; a file name uses a separate drafter (MTP or DFlash2); none turns drafting off. Separate several with commas. A cheap n-gram drafter always runs alongside them. With the layer split, a mixture of experts uses a DFlash2 drafter only when it is named here, and needs Ares 0.1.2 or newer for it. Left empty, Ares downloads the drafters it knows for the model, measures at the first load which is fastest, for up to 8 minutes, and keeps the answer."
    ),
    opt!(
        "draft-vocab",
        "--draft-vocab",
        "Draft vocabulary",
        "Speculative decoding and batching",
        Model,
        Path,
        "all tokens",
        "Limits which tokens the drafters may propose.",
        "A file with one token id per line. A shorter list makes each draft cheaper. Only used with an MTP or DFlash drafter."
    ),
    opt!(
        "draft-device",
        "--draft-device",
        "Drafter GPU",
        "Speculative decoding and batching",
        Model,
        Text,
        "measured at the first load when GPUs leaves a GPU unused, else beside the model's output head",
        "Runs a mixture-of-experts model's DFlash drafter on a GPU the model does not use.",
        "For Flash-Next and Qwen4-35B-A3B with a DFlash drafter. A GPU number (1) or name (CUDA1) that GPUs leaves out, or head to keep the drafter beside the model's output head. The drafter's weights and context then use that GPU, leaving the model's GPU more room for experts; a slower card there drafts more slowly. Not yet for the MTP block, the 27B, a model split by layers, or a GPU of another backend than the model's."
    ),
    opt!(
        "batch-size",
        "--batch-size",
        "Prompt batch size",
        "Speculative decoding and batching",
        Model,
        Number,
        "Ares decides",
        "The most prompt tokens processed in one step when no other request is running.",
        "At least 8. Only mixture-of-experts models can go above the micro-batch size; for a dense model it equals the micro-batch size."
    ),
    opt!(
        "ubatch-size",
        "--ubatch-size",
        "Micro-batch size",
        "Speculative decoding and batching",
        Model,
        Number,
        "Ares decides",
        "The most prompt tokens in one step while other requests wait or run.",
        "At least 8. Dense models use 512; a mixture of experts sizes it from GPU memory. A larger value for a mixture sets how wide a prompt read alone runs, in VRAM its expert slots lend for it."
    ),
    opt!(
        "window",
        "--window",
        "Draft window",
        "Speculative decoding and batching",
        Model,
        Number,
        "8 (dense models), 4 (mixtures of experts)",
        "The most tokens checked per request in one step: the new token plus its drafts.",
        "Each extra token costs VRAM for every parallel request (about 5 MiB for the 27B). At least 2; a mixture allows at most 8, and a context precision of q7 at most 32. Only used with a model drafter."
    ),
    opt!(
        "expert-prune",
        "--expert-prune",
        "Expert pruning",
        "Speculative decoding and batching",
        Model,
        Text,
        "off",
        "Mixture-of-experts models only: avoid waiting for experts that only the SSD holds.",
        "A rule and a rank such as similar:8. skip leaves such an expert out, router uses the next-best expert already in memory, and similar uses the most similar one in memory, from that rank of pick onward. Faster, but it changes the output."
    ),
    opt!(
        "ngram-table",
        "--ngram-table",
        "N-gram table file",
        "Speculative decoding and batching",
        Model,
        Path,
        "the model's own",
        "Qwen4-35B-A3B: read the model's n-gram table from another file.",
        "A GGUF that holds only per_layer_token_embd.weight, in BF16, Q8_0, Q5_1, IQ4_NL or, from Ares 0.2 on, FP8; its own precision is used. With it, the quant's second file, which holds only the table, need not be there. RAM and VRAM use stay the same: rows are read from the file as tokens need them."
    ),
    select!(
        "mtp-window",
        "--mtp-window",
        "MTP long-context window",
        "Speculative decoding and batching",
        Model,
        "off",
        "At long context, MTP drafts attend over the newest tokens, not the indexer's picks.",
        "For mixture-of-experts models with an MTP block (Qwen4-35B-A3B, Flash-Next). On, the MTP block's drafts past the first 2,051 tokens attend over a window of the newest tokens instead of the indexer's picks, as wide as the load measures to cost no more. In Ares' measurements the 35B drafted no faster with it from 128K to 508K tokens, and Ares 0.2 no longer has it.",
        ["on", "off"]
    ),
    // LoRA adapters.
    opt!(
        "lora",
        "--lora",
        "LoRA adapters",
        "LoRA adapters",
        Model,
        List,
        "none",
        "LoRA adapter files applied to the model, each at scale 1.",
        "GGUF files in llama.cpp's LoRA format, made for this model, separated by commas. A request can choose adapters and scales of its own with its lora field."
    ),
    opt!(
        "lora-scaled",
        "--lora-scaled",
        "Scaled LoRA adapters",
        "LoRA adapters",
        Model,
        List,
        "none",
        "LoRA adapter files, each with a scale of its own.",
        "Written FILE:SCALE, for example /models/style.gguf:0.5, separated by commas. The scale may be negative."
    ),
    opt!(
        "lora-init-without-apply",
        "--lora-init-without-apply",
        "Load adapters unapplied",
        "LoRA adapters",
        Model,
        Toggle,
        "off",
        "Load the LoRA adapters with scale 0, so only requests that ask use them.",
        "A request turns one on with its lora field."
    ),
    // Images.
    opt!(
        "mmproj",
        "--mmproj",
        "Image projector",
        "Images",
        Model,
        Path,
        "none (no images)",
        "The mmproj GGUF file that lets the model read images.",
        "Without it, requests that contain images are refused. Images must be sent inline as data URLs; Ares does not download image links."
    ),
    select!(
        "mmproj-weights",
        "--mmproj-weights",
        "Projector location",
        "Images",
        Model,
        "ram",
        "Keep the image projector in RAM or in VRAM between images.",
        "ram uses no VRAM, but the projector is uploaded again for every new image. vram makes images faster but takes VRAM from the context: about 0.9 GiB for the Qwen3.8 projector, 1.75 GiB for Muse Glimmer's in Q4_K_M.",
        ["", "ram", "vram"]
    ),
    opt!(
        "image-max-tokens",
        "--image-max-tokens",
        "Tokens per image",
        "Images",
        Model,
        Number,
        "4096 (Qwen), 1024 (Muse Glimmer), 3025 (Mistral 5 Nano)",
        "The most tokens a single image is turned into.",
        "From 8 to 4096. A larger image is scaled down to fit. Fewer tokens use less context and less VRAM (at 4096 about 340 MiB for Qwen, 525 MiB for Muse Glimmer; at 3025 684 MiB for Mistral 5 Nano)."
    ),
    // Chat template.
    opt!(
        "chat-var",
        "--chat-var",
        "Template variables",
        "Chat template",
        Model,
        ChatVar,
        "none",
        "Values passed to the model's chat template.",
        "One NAME=VALUE per line, for example add_vision_id=true. A value that reads as JSON is passed as JSON. If a name repeats, the last value wins."
    ),
    opt!(
        "chat-template-file",
        "--chat-template-file",
        "Custom template",
        "Chat template",
        Model,
        Path,
        "the model's own",
        "A Jinja chat template file to use instead of the one in the model file.",
        "Used for every conversation with this model."
    ),
    // Request queue.
    opt!(
        "queue",
        "--queue",
        "Queue limit",
        "Request queue",
        Model,
        Number,
        "no limit",
        "The most requests that may wait while all parallel slots are busy.",
        "A request beyond the limit is refused with 503 and a Retry-After header, unless it has a higher priority than one still waiting, which is then refused instead."
    ),
    opt!(
        "generation-floor",
        "--generation-floor",
        "Reply speed floor",
        "Request queue",
        Model,
        Number,
        "15",
        "Tokens per second that replies in progress keep while a new prompt is read.",
        "Keeps streaming replies moving when a long prompt arrives. The new prompt gets the rest of the GPU time, and at least half of it. 0 reads new prompts first, at full speed."
    ),
    opt!(
        "watchdog",
        "--watchdog",
        "Stuck-step watchdog",
        "Request queue",
        Model,
        Number,
        "600",
        "Seconds one step may take before Ares treats the model as stuck.",
        "When a step takes longer, the requests in progress fail with 503 and the reason, and Ares reloads the model in place. 0 turns the watchdog off."
    ),
    opt!(
        "step-profile",
        "--step-profile",
        "Step profile",
        "Request queue",
        Model,
        Number,
        "off",
        "Logs a profile of the model's steps every this many steps.",
        "For diagnosing speed: the log shows the host's time recording and waiting, and on Vulkan also the GPU's time in commands and between them. At least 1. It costs the GPU a little time between commands, so leave it empty in normal use."
    ),
    // Thinking.
    basic!(select!(
        "reasoning",
        "--reasoning",
        "Thinking",
        "Thinking",
        Model,
        "auto",
        "Whether the model thinks before it answers.",
        "on or off forces it; auto leaves it to the chat template.",
        ["", "on", "off", "auto"]
    )),
    select!(
        "reasoning-format",
        "--reasoning-format",
        "Thinking output",
        "Thinking",
        Model,
        "auto",
        "Where the model's thinking appears in a response.",
        "auto puts it in a separate reasoning_content field, also when streaming. none leaves it in the reply text, tags included.",
        ["", "auto", "none"]
    ),
    opt!(
        "reasoning-effort",
        "--reasoning-effort",
        "Reasoning effort",
        "Thinking",
        Model,
        Text,
        "default",
        "How hard the model thinks, for chat templates that offer levels.",
        "A level the template knows, such as low or medium; Mistral 5 Nano knows low, high and max. default leaves it to the template."
    ),
    opt!(
        "reasoning-preserve",
        "--reasoning-preserve",
        "Keep earlier thinking",
        "Thinking",
        Model,
        Toggle,
        "on",
        "Keep the thinking of earlier turns in the conversation.",
        "Leave this on: a conversation can continue from the prompt cache only if its earlier thinking is kept."
    ),
    opt!(
        "reasoning-budget-tokens",
        "--reasoning-budget-tokens",
        "Thinking budget",
        "Thinking",
        Model,
        Number,
        "no limit",
        "The most tokens the model may spend thinking in one reply.",
        "When the budget runs out, Ares writes the budget message, ends the thinking, and the model answers."
    ),
    opt!(
        "reasoning-budget-message",
        "--reasoning-budget-message",
        "Budget message",
        "Thinking",
        Model,
        Text,
        "none",
        "Text inserted when the thinking budget runs out.",
        "Only used with a thinking budget."
    ),
    opt!(
        "reasoning-loop-tokens",
        "--reasoning-loop-tokens",
        "Loop guard length",
        "Thinking",
        Model,
        Number,
        "512",
        "Ends the thinking when its last this many tokens go round one cycle.",
        "The thinking ends as a spent budget ends it, and the answer follows. At least twice the loop guard cycle; 0 looks for no loop. A request's own reasoning_loop_tokens overrides it."
    ),
    opt!(
        "reasoning-loop-period",
        "--reasoning-loop-period",
        "Loop guard cycle",
        "Thinking",
        Model,
        Number,
        "64",
        "The longest cycle, in tokens, that the loop guard counts as a loop.",
        "1 to 1024, and at most half the loop guard length."
    ),
    opt!(
        "reasoning-loop-passages",
        "--reasoning-loop-passages",
        "Repeated passages",
        "Thinking",
        Model,
        Float,
        "off",
        "Ends the thinking when much of it repeats passages it already wrote.",
        "The share, 0 to 1, of the thinking's last 1024 tokens that lies in passages of 16 tokens written three times or more; 0 is off. It catches longer or changing loops, but repeated code, tables or lists count too, so it is off unless set: 0.5 leaves a thinking that quotes itself."
    ),
    // Sampling defaults.
    opt!(
        "temperature",
        "--temperature",
        "Temperature",
        "Sampling defaults",
        Model,
        Float,
        "the model file's, else 0",
        "How random replies are; 0 always picks the most likely token.",
        "0 or more. Higher values give more varied, less predictable text. Left empty, Ares 0.2 and newer take the value in the model file, if it has one; older versions take 0. Set 0 for the same reply every time."
    ),
    opt!(
        "top-k",
        "--top-k",
        "Top K",
        "Sampling defaults",
        Model,
        Number,
        "the model file's, else 0 (all)",
        "Only consider the K most likely tokens.",
        "A number of tokens; 0 considers all of them."
    ),
    opt!(
        "top-p",
        "--top-p",
        "Top P",
        "Sampling defaults",
        Model,
        Float,
        "the model file's, else 1 (all)",
        "Only consider the most likely tokens that together reach probability P.",
        "Above 0 and at most 1; 1 considers all tokens."
    ),
    opt!(
        "min-p",
        "--min-p",
        "Min P",
        "Sampling defaults",
        Model,
        Float,
        "the model file's, else 0 (off)",
        "Drop tokens less than P times as likely as the most likely one.",
        "From 0 to 1; 0 keeps all tokens."
    ),
    opt!(
        "typical-p",
        "--typical-p",
        "Typical P",
        "Sampling defaults",
        Model,
        Float,
        "1 (off)",
        "Locally typical sampling: prefer tokens about as surprising as average.",
        "Above 0 and at most 1; 1 turns it off."
    ),
    opt!(
        "top-n-sigma",
        "--top-n-sigma",
        "Top N sigma",
        "Sampling defaults",
        Model,
        Float,
        "0 (off)",
        "Only keep tokens within N standard deviations of the most likely one.",
        "0 or less turns it off."
    ),
    opt!(
        "xtc-probability",
        "--xtc-probability",
        "XTC probability",
        "Sampling defaults",
        Model,
        Float,
        "0 (off)",
        "XTC: the chance of removing the most likely tokens, for more varied text.",
        "From 0 to 1; 0 turns XTC off."
    ),
    opt!(
        "xtc-threshold",
        "--xtc-threshold",
        "XTC threshold",
        "Sampling defaults",
        Model,
        Float,
        "0.1",
        "XTC: the probability above which a token counts as a top choice.",
        "From 0 to 1."
    ),
    opt!(
        "dynatemp-range",
        "--dynatemp-range",
        "Dynamic temperature range",
        "Sampling defaults",
        Model,
        Float,
        "0 (off)",
        "Let the temperature move up or down by this much, depending on how sure the model is.",
        "The temperature varies around the base temperature with the entropy of the next-token choice. 0 turns it off."
    ),
    opt!(
        "dynatemp-exponent",
        "--dynatemp-exponent",
        "Dynamic temperature exponent",
        "Sampling defaults",
        Model,
        Float,
        "1",
        "How strongly the model's certainty moves the dynamic temperature.",
        "0 or more."
    ),
    opt!(
        "repeat-penalty",
        "--repeat-penalty",
        "Repeat penalty",
        "Sampling defaults",
        Model,
        Float,
        "1 (off)",
        "Make recently used tokens less likely, by this factor.",
        "Above 0; 1 turns it off. Looks at the tokens in the penalty window."
    ),
    opt!(
        "presence-penalty",
        "--presence-penalty",
        "Presence penalty",
        "Sampling defaults",
        Model,
        Float,
        "0 (off)",
        "Make a token less likely once it has appeared at all.",
        "From -2 to 2. Positive values push the model toward new words; looks at the tokens in the penalty window."
    ),
    opt!(
        "frequency-penalty",
        "--frequency-penalty",
        "Frequency penalty",
        "Sampling defaults",
        Model,
        Float,
        "0 (off)",
        "Make a token less likely each time it appears again.",
        "From -2 to 2. Positive values reduce word-for-word repetition; looks at the tokens in the penalty window."
    ),
    opt!(
        "repeat-last-n",
        "--repeat-last-n",
        "Penalty window",
        "Sampling defaults",
        Model,
        Number,
        "64",
        "How many recent tokens the repeat, presence and frequency penalties look at.",
        "From 0 to 1024; 0 turns these three penalties off."
    ),
    opt!(
        "dry-multiplier",
        "--dry-multiplier",
        "DRY strength",
        "Sampling defaults",
        Model,
        Float,
        "0 (off)",
        "DRY discourages repeating earlier phrases; this sets how strongly.",
        "0 or more; 0 turns DRY off."
    ),
    opt!(
        "dry-base",
        "--dry-base",
        "DRY base",
        "Sampling defaults",
        Model,
        Float,
        "1.75",
        "How quickly the DRY penalty grows with the length of a repeat.",
        "0 or more."
    ),
    opt!(
        "dry-allowed-length",
        "--dry-allowed-length",
        "DRY allowed length",
        "Sampling defaults",
        Model,
        Number,
        "2",
        "Repeats up to this many tokens long are not penalized by DRY.",
        "Up to 1024."
    ),
    opt!(
        "dry-penalty-last-n",
        "--dry-penalty-last-n",
        "DRY window",
        "Sampling defaults",
        Model,
        Number,
        "64",
        "How many recent tokens DRY searches for repeats.",
        "Up to 1024."
    ),
    opt!(
        "dry-sequence-breakers",
        "--dry-sequence-breakers",
        "DRY breakers",
        "Sampling defaults",
        Model,
        Json,
        "[\"\\n\", \":\", \"\\\"\", \"*\"]",
        "Strings that end a repeat, so DRY does not count across them.",
        "A JSON array of strings."
    ),
    select!(
        "mirostat",
        "--mirostat",
        "Mirostat",
        "Sampling defaults",
        Model,
        "off",
        "Use Mirostat instead of the other samplers, to keep the text's surprise steady.",
        "0 turns it off; 1 is Mirostat, 2 is Mirostat 2.0.",
        ["", "0", "1", "2"]
    ),
    opt!(
        "mirostat-tau",
        "--mirostat-tau",
        "Mirostat target",
        "Sampling defaults",
        Model,
        Float,
        "5",
        "Mirostat's target surprise; lower values give more focused text.",
        "Above 0."
    ),
    opt!(
        "mirostat-eta",
        "--mirostat-eta",
        "Mirostat rate",
        "Sampling defaults",
        Model,
        Float,
        "0.1",
        "How quickly Mirostat adjusts toward its target.",
        "0 or more."
    ),
    opt!(
        "samplers",
        "--samplers",
        "Sampler order",
        "Sampling defaults",
        Model,
        Text,
        "penalties,dry,top_n_sigma,top_k,typ_p,top_p,min_p,xtc,temperature",
        "Which samplers run, and in what order.",
        "Names separated by commas. penalties and dry come first, once each, followed by at most 16 others."
    ),
    opt!(
        "seed",
        "--seed",
        "Seed",
        "Sampling defaults",
        Model,
        Number,
        "a new one per request",
        "A fixed random seed for requests that do not set one.",
        "With a fixed seed the same prompt gives the same reply. A request can still ask for a random one with seed -1."
    ),
    // Reply length, shown with the context.
    basic!(opt!(
        "max-tokens",
        "--max-tokens",
        "Default reply limit",
        "Context and parallel requests",
        Model,
        Number,
        "none",
        "The most tokens in a reply when the request sets no limit.",
        "At least 1. A request's own max_tokens overrides it. Without either, a reply ends when the model stops or the context is full."
    )),
    opt!(
        "max-tokens-limit",
        "--max-tokens-limit",
        "Hard reply limit",
        "Context and parallel requests",
        Model,
        Number,
        "none",
        "The most tokens any reply may have, even if the request asks for more.",
        "A request that asks for more is capped, and the response header x-ares-max-tokens-limit says so. A request with no limit gets the default reply limit, or this. Must not be below the default reply limit."
    ),
    opt!(
        "max-request-context",
        "--max-request-context",
        "Context per request",
        "Context and parallel requests",
        Model,
        Number,
        "none (the whole context)",
        "The most context one request may hold, its prompt and reply together.",
        "At least 2. A prompt this long or longer is refused with 400 (context_length_exceeded), and a reply ends with length when prompt and reply reach it. It reserves nothing: set it to the context length divided by the agents that must run side by side, so one long conversation cannot take the whole context. Ares reports it as the model's context length in /v1/models and /props. Set above the length the model was trained for, it lets one request go past it, with positions scaled by YaRN."
    ),
    opt!(
        "repeat-run-tokens",
        "--repeat-run-tokens",
        "Repeat guard",
        "Context and parallel requests",
        Model,
        Number,
        "256",
        "Ends a reply when one token comes this many times in a row.",
        "The reply ends as a token limit ends it. 0 looks for none. A request's own repeat_run_tokens overrides it."
    ),
    // Server-wide options. They are edited in Settings and shown read-only on
    // the configuration page.
    opt!(
        "host",
        "--host",
        "Ares address",
        "Server",
        Server,
        Text,
        "127.0.0.1",
        "The address Ares listens on.",
        "Easy-Ares keeps Ares on a private loopback address and serves the public API itself."
    ),
    opt!(
        "port",
        "--port",
        "Ares port",
        "Server",
        Server,
        Number,
        "8000",
        "The port Ares listens on.",
        "Easy-Ares chooses Ares' internal port and forwards requests to it."
    ),
    opt!(
        "timeout",
        "--timeout",
        "Client timeout",
        "Server",
        Server,
        Number,
        "600",
        "Seconds a client may take to send a request or to receive each part of a reply.",
        "After that the connection is closed. A slow reply from the model never triggers it."
    ),
    secret!(opt!(
        "api-key",
        "--api-key",
        "API keys",
        "Server",
        Server,
        Text,
        "none",
        "Keys a request must carry to use Ares.",
        "Easy-Ares hands Ares the keys of its own public API key setting in a private key file, never on the command line, and adds a key to the requests it forwards."
    )),
    opt!(
        "api-key-file",
        "--api-key-file",
        "API key file",
        "Server",
        Server,
        Path,
        "none",
        "A file of more API keys, one per line.",
        "Lines that begin with # are comments."
    ),
    opt!(
        "allowed-hosts",
        "--allowed-hosts",
        "Allowed host names",
        "Server",
        Server,
        Text,
        "local names only",
        "Extra host names Ares answers to, besides its local ones.",
        "Comma-separated, or * for any name. Easy-Ares always reaches Ares under its local address, so this matters only for clients that connect to Ares' internal port directly."
    ),
    opt!(
        "cors-origins",
        "--cors-origins",
        "CORS origins",
        "Server",
        Server,
        Text,
        "none",
        "Websites whose pages may call the API from a browser.",
        "Comma-separated origins such as https://chat.example.org, or * for any. This also applies to requests through Easy-Ares' public API. Pages on this machine are always allowed."
    ),
    select!(
        "log-format",
        "--log-format",
        "Log format",
        "Server",
        Server,
        "text",
        "The format of the Ares log.",
        "text is a short form for reading; json is the full log, one JSON object per line.",
        ["", "text", "json"]
    ),
    opt!(
        "log-file",
        "--log-file",
        "Log file",
        "Server",
        Server,
        Path,
        "none",
        "Also append the Ares log to this file.",
        "Easy-Ares captures the log for the Logs page either way."
    ),
    opt!(
        "log-text",
        "--log-text",
        "Log prompts and replies",
        "Server",
        Server,
        Toggle,
        "off",
        "Write every prompt and reply into the Ares log.",
        "Off by default for privacy. Turn it on only to debug."
    ),
    opt!(
        "vram",
        "--vram",
        "VRAM limit",
        "Server",
        Server,
        Size,
        "92% of each GPU's memory",
        "The most VRAM Ares may use on each GPU, for all models together.",
        "One size for every GPU (10G) or one per GPU (0:10G,1:11G). Left empty, Easy-Ares gives Ares 92% of each GPU's memory; with a limit Ares keeps no reserve for a display or other programs, so lower it if they need more. On the Vulkan backend there is no limit unless you set one. A configuration can set an exclusive limit instead."
    ),
    select!(
        "backend",
        "--backend",
        "GPU backend",
        "Server",
        Server,
        "CUDA where there is an NVIDIA GPU this build runs, HIP where every card is an RX 9000, else Vulkan",
        "How Ares runs the GPUs: CUDA for NVIDIA cards, HIP or Vulkan for others.",
        "Each runs every model Ares knows, with images. HIP needs Ares 0.2 and ROCm 7, and runs AMD's RX 9000 cards faster with several requests at once; RX 7000 and 6000 are not tested on it. Vulkan runs any other card; Ares has tried one integrated Intel GPU, and only from 0.2 on. Leave it empty unless Ares picks the wrong one.",
        ["cuda", "hip", "vulkan"]
    ),
];

pub fn find(key: &str) -> Option<&'static OptionSpec> {
    OPTIONS.iter().find(|o| o.key == key)
}

/// What became of an Ares option in a later build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "to", rename_all = "kebab-case")]
pub enum ChangeKind {
    /// The option is now called this; the value carries over.
    Renamed(&'static str),
    /// The option is gone; a configuration drops it.
    Removed,
    /// Same name, different meaning: worth a look, nothing to migrate.
    Meaning,
}

/// A known change of an Ares option. `ares --help` cannot tell a rename
/// from a removal plus an addition, so the changes are written down here;
/// they only propose migrations (Configurations → Compatibility), which the
/// user accepts line by line. Add an entry when Ares renames, removes or
/// changes an option (see "When Ares changes" in docs/ares-compatibility.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OptionChange {
    /// The configuration key as it was.
    pub key: &'static str,
    /// The first Ares commit with the change.
    pub since_commit: &'static str,
    #[serde(flatten)]
    pub kind: ChangeKind,
    pub note: &'static str,
}

/// Known option changes, oldest first.
pub static OPTION_CHANGES: &[OptionChange] = &[
    OptionChange {
        key: "keys",
        since_commit: "f30e04b",
        kind: ChangeKind::Removed,
        note: "Ares always keeps a mixture's indexer keys in f16 now, which takes half the VRAM of f32; there is nothing left to choose",
    },
    OptionChange {
        key: "mtp-window",
        since_commit: "8235201",
        kind: ChangeKind::Removed,
        note: "Ares 0.2 no longer has this window for the MTP block: it drafted no faster with it; drafting itself stays as it was",
    },
    // Only for the end-to-end tests, which run a fake Ares without --window.
    #[cfg(feature = "test-fixture")]
    OptionChange {
        key: "window",
        since_commit: "fake",
        kind: ChangeKind::Removed,
        note: "test fixture only: the fake Ares variant no-window has no sliding window",
    },
];

/// Groups in display order, each with a one-line note the dashboard shows
/// in the tooltip beside the group's heading.
pub static GROUPS: &[(&str, &str)] = &[
    ("Identity", ""),
    (
        "GPU placement",
        "Which GPUs hold the model. Left empty, Ares decides from the GPUs and the model, and its log says how.",
    ),
    (
        "Context and parallel requests",
        "How much conversation the model can hold, how many requests run at once, and how long a reply may be. Context and parallel requests decide most of the VRAM the model uses.",
    ),
    (
        "Memory and prompt cache",
        "This model's RAM, and a cache on disk that lets long conversations resume without being processed again.",
    ),
    (
        "Speculative decoding and batching",
        "Drafting guesses ahead to make replies faster; batch sizes trade memory for prompt speed. Ares picks values that suit the model when these are empty.",
    ),
    (
        "LoRA adapters",
        "Small files that adjust a model without changing it.",
    ),
    (
        "Images",
        "Image input. It needs the model's mmproj projector file.",
    ),
    (
        "Chat template",
        "How conversations are formatted for the model.",
    ),
    (
        "Request queue",
        "What happens when more requests arrive than can run at once.",
    ),
    (
        "Thinking",
        "For models that think before they answer. A request can override each of these for itself.",
    ),
    (
        "Sampling defaults",
        "Used when a request does not set the field itself; a request's own value always wins. Where neither sets one, Ares 0.2 and newer take the temperature, top K, top P and min P the model file recommends; older versions, and files that recommend none, always pick the most likely token.",
    ),
    (
        "Server",
        "Shared by every configuration. Change these in Settings.",
    ),
];

pub fn group_order() -> Vec<&'static str> {
    GROUPS.iter().map(|(name, _)| *name).collect()
}

pub fn group_notes() -> std::collections::BTreeMap<&'static str, &'static str> {
    GROUPS
        .iter()
        .filter(|(_, note)| !note.is_empty())
        .copied()
        .collect()
}

/// Validate one option value. Unknown keys are accepted but held to the common
/// rules so a future Ares option can still be edited from the advanced table.
pub fn validate_value(key: &str, value: &Value) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("option name is empty".into());
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "option name '{key}' has characters Ares does not accept"
        ));
    }
    if value.is_null() {
        return Ok(());
    }
    let spec = find(key);
    match spec.map(|s| s.control) {
        Some(Control::Toggle) => {
            if value.as_bool().is_none() {
                return Err("must be true or false".into());
            }
        }
        Some(Control::Number) => {
            if value.as_i64().is_none() && value.as_u64().is_none() {
                return Err("must be a whole number".into());
            }
        }
        Some(Control::Float) => {
            if value.as_f64().is_none() {
                return Err("must be a number".into());
            }
        }
        Some(Control::Size) => {
            let text = as_text(value)?;
            if !valid_size(&text) {
                return Err("must be a size such as 512M, 16G or 1.5G".into());
            }
        }
        Some(Control::Select) => {
            let text = as_text(value)?;
            if let Some(spec) = spec
                && !text.is_empty()
                && !spec.choices.contains(&text.as_str())
            {
                return Err(format!("must be one of {}", spec.choices.join(", ")));
            }
        }
        Some(Control::List) | Some(Control::ChatVar) => match value {
            Value::Array(items) => {
                for item in items {
                    let text = as_text(item)?;
                    if text.contains(',') && key != "chat-var" {
                        return Err("list items must not contain commas".into());
                    }
                    if text.contains('\n') || text.contains('\r') {
                        return Err("must not contain newlines".into());
                    }
                }
            }
            Value::String(text) => {
                if text.contains('\n') || text.contains('\r') {
                    return Err("must not contain newlines".into());
                }
            }
            _ => return Err("must be a string or a list of strings".into()),
        },
        Some(Control::Json) => {
            let text = as_text(value)?;
            serde_json::from_str::<Value>(&text).map_err(|e| format!("invalid JSON: {e}"))?;
        }
        Some(Control::Path) => {
            let text = as_text(value)?;
            if text.contains('\n') || text.contains('\r') {
                return Err("path must not contain newlines".into());
            }
        }
        Some(Control::Text) | None => {
            let text = as_text(value)?;
            if text.contains('\n') || text.contains('\r') {
                return Err("must not contain newlines".into());
            }
            if text.len() > 16 * 1024 {
                return Err("value is too long".into());
            }
        }
    }
    match key {
        "reasoning-loop-period" if !value.as_u64().is_some_and(|n| (1..=1024).contains(&n)) => {
            return Err("must be from 1 to 1024".into());
        }
        "reasoning-loop-tokens" | "repeat-run-tokens" if value.as_u64().is_none() => {
            return Err("must be 0 or more".into());
        }
        "reasoning-loop-passages" if !value.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)) => {
            return Err("must be from 0 to 1".into());
        }
        "draft-device" if !as_text(value).is_ok_and(|text| valid_draft_device(text.trim())) => {
            return Err("must be a GPU number (1), a GPU name (CUDA1) or head".into());
        }
        "max-request-context" if !value.as_u64().is_some_and(|n| n >= 2) => {
            return Err("must be at least 2 tokens".into());
        }
        "step-profile" if !value.as_u64().is_some_and(|n| n >= 1) => {
            return Err("must be at least 1 step".into());
        }
        "cache-write-budget"
            if !as_text(value)
                .ok()
                .and_then(|text| crate::memory::parse_size(&text))
                .is_some_and(|bytes| bytes >= 1 << 30) =>
        {
            return Err("must be at least 1G".into());
        }
        _ => {}
    }
    Ok(())
}

/// The words `drafters` takes besides file names: the model's MTP block,
/// the model's own DFlash2 drafter (Ares downloads it) and no drafting.
pub const DRAFTER_KINDS: &[&str] = &["mtp", "dflash", "none"];

/// Whether an item of `drafters` is a kind rather than a file.
pub fn is_drafter_kind(item: &str) -> bool {
    DRAFTER_KINDS.contains(&item)
}

/// One device as Ares reads `--draft-device` (`plan::device_names`): its
/// number (`1`), its name (`CUDA1`, `ROCm1`, `Vulkan1`, in any case) or `head`.
fn valid_draft_device(text: &str) -> bool {
    if text.eq_ignore_ascii_case("head") {
        return true;
    }
    let digits = text.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let backend = text[..text.len() - digits.len()].to_ascii_lowercase();
    matches!(backend.as_str(), "" | "cuda" | "rocm" | "vulkan")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn as_text(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err("must be a string, number or boolean".into()),
    }
}

pub fn valid_size(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }
    let mut chars = text.chars().peekable();
    let mut digits = 0usize;
    let mut dot = false;
    while let Some(c) = chars.peek().copied() {
        if c.is_ascii_digit() {
            digits += 1;
            chars.next();
        } else if c == '.' && !dot {
            dot = true;
            chars.next();
        } else {
            break;
        }
    }
    if digits == 0 {
        return false;
    }
    let suffix: String = chars.collect::<String>().to_ascii_lowercase();
    matches!(
        suffix.as_str(),
        "" | "k"
            | "m"
            | "g"
            | "t"
            | "p"
            | "kb"
            | "mb"
            | "gb"
            | "tb"
            | "pb"
            | "kib"
            | "mib"
            | "gib"
            | "tib"
            | "pib"
            | "b"
    )
}

/// Ares flags that are not options a configuration could set: they print
/// information and exit, name a file of options that Easy-Ares never uses,
/// or serve only a model given by name (fetched from Hugging Face), while a
/// configuration always names a model file.
pub const NOT_OPTIONS: &[&str] = &[
    "--help",
    "--version",
    "--config",
    "--help-json",
    "--check-preset",
    "--list-devices",
    "--quant",
    "--models-dir",
];

/// Compare the flags in an `ares --help` text with the catalog.
///
/// Only catalog entries that Ares receives as a `--flag` are compared: preset
/// keys such as `aliases` and Easy-Ares additions such as `exclusive-vram` are
/// not Ares flags. A `--no-x` flag is the off form of the switch `--x`.
/// `managed` lists the flags Easy-Ares sets itself; seen but uncatalogued,
/// they are reported as handled rather than missing.
pub fn flag_coverage(help: &str, managed: &[&str]) -> serde_json::Value {
    use std::collections::BTreeSet;

    let seen: BTreeSet<String> = help
        .split_whitespace()
        .map(|token| token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-'))
        .filter(|token| token.starts_with("--") && token.len() > 2)
        .map(str::to_owned)
        .collect();
    let catalog: BTreeSet<String> = OPTIONS
        .iter()
        .filter(|o| o.scope != Scope::Easy && o.flag.starts_with("--"))
        .map(|o| o.flag.to_owned())
        .collect();
    let handled = |flag: &str| NOT_OPTIONS.contains(&flag) || managed.contains(&flag);
    let negation_of_catalogued = |flag: &str| {
        flag.strip_prefix("--no-")
            .is_some_and(|rest| catalog.contains(&format!("--{rest}")))
    };

    let missing: Vec<&String> = seen
        .iter()
        .filter(|f| !catalog.contains(*f) && !handled(f) && !negation_of_catalogued(f))
        .collect();
    let handled_by_easy_ares: Vec<&String> = seen
        .iter()
        .filter(|f| !catalog.contains(*f) && handled(f))
        .collect();
    let absent: Vec<&String> = catalog.difference(&seen).collect();
    serde_json::json!({
        "flags_seen": seen.len(),
        "catalog": catalog.len(),
        "missing_from_catalog": missing,
        "not_in_this_build": absent,
        "handled_by_easy_ares": handled_by_easy_ares,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines in the layout of Ares `0a8ffef`'s --help.
    const HELP_SAMPLE: &str = "\
OPTIONS:
        --config <FILE>        A file of options
    -h, --help                 Print this help
    -V, --version              Print the version
        --models-preset <FILE> Serve several models from a preset file
        --context <TOKENS>     Tokens of sequence state
        --reasoning-preserve, --no-reasoning-preserve
                               Whether the thinking of earlier turns stays
        --brand-new <N>        An option the catalog does not know yet
";

    #[test]
    fn flag_coverage_ignores_negations_meta_flags_and_non_flag_keys() {
        let report = flag_coverage(HELP_SAMPLE, &["--models-preset"]);
        let list = |key: &str| -> Vec<String> {
            report[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };

        // Only a genuinely unknown option is missing: not the off form of a
        // catalogued switch, not --help/--version/--config, not a managed flag.
        assert_eq!(list("missing_from_catalog"), ["--brand-new"]);
        assert_eq!(
            list("handled_by_easy_ares"),
            ["--config", "--help", "--models-preset", "--version"]
        );

        // Preset keys and Easy-Ares additions are never reported as absent.
        let absent = list("not_in_this_build");
        for key in [
            "aliases",
            "load-on-startup",
            "idle-unload",
            "exclusive-vram",
        ] {
            assert!(!absent.iter().any(|f| f == key), "{key} reported absent");
        }
        assert!(absent.iter().all(|f| f.starts_with("--")));
        assert!(
            !absent
                .iter()
                .any(|f| f == "--context" || f == "--reasoning-preserve")
        );
    }

    #[test]
    fn only_the_basic_mode_options_are_basic() {
        // The settings Basic mode shows (docs/simple-mode.md).

        let mut basic: Vec<_> = OPTIONS
            .iter()
            .filter(|o| o.scope != Scope::Server && !o.advanced)
            .map(|o| o.key)
            .collect();
        basic.sort();
        assert_eq!(
            basic,
            [
                "context",
                "kv",
                "max-tokens",
                "model",
                "parallel",
                "reasoning"
            ]
        );
        // Server options are edited in Settings and never hidden.
        assert!(
            OPTIONS
                .iter()
                .all(|o| o.scope != Scope::Server || !o.advanced)
        );
    }

    #[test]
    fn every_option_is_described_for_the_dashboard() {
        let groups = group_order();
        for option in OPTIONS {
            let key = option.key;
            assert!(!option.label.is_empty(), "{key}: no label");
            assert!(!option.default.is_empty(), "{key}: no default");
            assert!(!option.help.is_empty(), "{key}: no help");
            // The summary opens the tooltip: one short sentence.
            let summary = option.summary;
            assert!(summary.ends_with('.'), "{key}: summary is not a sentence");
            assert!(
                summary.len() <= 100,
                "{key}: summary is {} characters; move detail to help",
                summary.len()
            );
            assert_ne!(summary, option.help, "{key}: help repeats the summary");
            assert!(groups.contains(&option.group), "{key}: unknown group");
        }
        for (group, note) in GROUPS {
            assert!(
                *group == "Identity" || note.ends_with('.'),
                "{group}: missing note"
            );
        }
    }

    #[test]
    fn every_key_is_unique() {
        let mut keys: Vec<_> = OPTIONS.iter().map(|o| o.key).collect();
        keys.sort();
        let mut dedup = keys.clone();
        dedup.dedup();
        assert_eq!(keys, dedup);
    }

    #[test]
    fn sizes_are_checked() {
        assert!(valid_size("16G"));
        assert!(valid_size("1.5G"));
        assert!(valid_size("512M"));
        assert!(!valid_size("G16"));
        assert!(!valid_size(""));
    }

    #[test]
    fn values_are_checked() {
        assert!(validate_value("parallel", &serde_json::json!(4)).is_ok());
        assert!(validate_value("parallel", &serde_json::json!("four")).is_err());
        assert!(validate_value("split", &serde_json::json!("tensor")).is_ok());
        assert!(validate_value("split", &serde_json::json!("diagonal")).is_err());
        assert!(validate_value("ram", &serde_json::json!("24G")).is_ok());
        assert!(validate_value("chat-var", &serde_json::json!(["a=b", "c=d"])).is_ok());
    }

    #[test]
    fn the_loop_guards_keep_to_ares_ranges() {
        use serde_json::json;
        assert!(validate_value("reasoning-loop-period", &json!(64)).is_ok());
        assert!(validate_value("reasoning-loop-period", &json!(0)).is_err());
        assert!(validate_value("reasoning-loop-period", &json!(2048)).is_err());
        assert!(validate_value("reasoning-loop-tokens", &json!(0)).is_ok());
        assert!(validate_value("repeat-run-tokens", &json!(-1)).is_err());
        assert!(validate_value("reasoning-loop-passages", &json!(0.5)).is_ok());
        assert!(validate_value("reasoning-loop-passages", &json!(1.5)).is_err());
        assert!(validate_value("backend", &json!("vulkan")).is_ok());
        assert!(validate_value("backend", &json!("hip")).is_ok());
        assert!(validate_value("backend", &json!("rocm")).is_err());
    }

    #[test]
    fn the_options_ares_added_in_december_keep_to_its_ranges() {
        use serde_json::json;
        assert!(validate_value("max-request-context", &json!(32768)).is_ok());
        assert!(validate_value("max-request-context", &json!(1)).is_err());
        assert!(validate_value("step-profile", &json!(64)).is_ok());
        assert!(validate_value("step-profile", &json!(0)).is_err());
        assert!(validate_value("cache-write-budget", &json!("20G")).is_ok());
        assert!(validate_value("cache-write-budget", &json!("512M")).is_err());
        assert!(validate_value("cache-write-budget", &json!("lots")).is_err());
        assert!(validate_value("mtp-window", &json!("on")).is_ok());
        assert!(validate_value("mtp-window", &json!("auto")).is_err());
        assert!(validate_value("ngram-table", &json!("/m/table-Q8_0.gguf")).is_ok());
        for key in [
            "max-request-context",
            "step-profile",
            "cache-write-budget",
            "mtp-window",
            "ngram-table",
        ] {
            let spec = find(key).unwrap();
            assert_eq!(spec.scope, Scope::Model, "{key}");
            assert!(spec.advanced, "{key}");
        }
    }

    #[test]
    fn draft_device_keeps_to_what_ares_takes() {
        use serde_json::json;
        for good in ["1", "CUDA1", "cuda1", "Vulkan0", "ROCm0", "head", "Head"] {
            assert!(
                validate_value("draft-device", &json!(good)).is_ok(),
                "{good}"
            );
        }
        assert!(validate_value("draft-device", &json!(1)).is_ok());
        for bad in ["", "CUDA", "1,2", "cuda 1", "gpu1", "tail"] {
            assert!(
                validate_value("draft-device", &json!(bad)).is_err(),
                "{bad}"
            );
        }
        let spec = find("draft-device").unwrap();
        assert_eq!(spec.scope, Scope::Model);
        assert!(spec.advanced);
    }
}
