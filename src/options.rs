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
        "The GGUF model file to serve; any part of a split model.",
        "The GGUF model file served under this configuration. A split model may name any of its parts."
    )),
    opt!(
        "aliases",
        "aliases",
        "Aliases",
        "Identity",
        Preset,
        List,
        "none",
        "More model ids this configuration answers to.",
        "More ids requests may use, separated by commas. Ares lists them on the model."
    ),
    opt!(
        "load-on-startup",
        "load-on-startup",
        "Load on startup",
        "Identity",
        Preset,
        Toggle,
        "false",
        "Load this model when Ares starts instead of at its first request.",
        "When enabled, Ares begins loading this model as soon as the server starts."
    ),
    opt!(
        "idle-unload",
        "idle-unload",
        "Idle unload",
        "Identity",
        Preset,
        Text,
        "never",
        "How long the model stays loaded without a request.",
        "Seconds, a number with s, m or h (90s, 30m, 2h), or never. Only one model may be the implicit active one."
    ),
    // Placement.
    opt!(
        "devices",
        "--devices",
        "CUDA devices",
        "Placement",
        Model,
        List,
        "all devices",
        "CUDA devices to use, by the driver's index.",
        "A comma-separated list such as 0,1. A GPU class the build does not run is skipped."
    ),
    select!(
        "split",
        "--split",
        "Split",
        "Placement",
        Model,
        "auto",
        "How the model is divided between devices.",
        "single: one device holds the model. tensor: every device holds a slice of every block. layer: every device holds a range of blocks.",
        ["", "single", "tensor", "layer"]
    ),
    opt!(
        "shares",
        "--shares",
        "Device shares",
        "Placement",
        Model,
        List,
        "by memory bandwidth",
        "Each device's share of the weights under a split.",
        "For example 0.625,0.375. Refused for Qwen3.8 Flash-Next, whose split is measured at load."
    ),
    // Sequence state.
    basic!(opt!(
        "context",
        "--context",
        "Context",
        "Sequence state",
        Model,
        Number,
        "model or free VRAM",
        "Tokens of sequence state for all sequences together.",
        "One request holds at most this or the model's own context. For a dense model the load fails if the devices cannot hold it."
    )),
    basic!(opt!(
        "parallel",
        "--parallel",
        "Parallel sequences",
        "Sequence state",
        Model,
        Number,
        "4",
        "Sequences that run at once; further requests wait.",
        "Each sequence takes VRAM for its recurrent state. Flash-Next supports at most 8."
    )),
    basic!(select!(
        "kv",
        "--kv",
        "K/V format",
        "Sequence state",
        Model,
        "q8",
        "Storage format of K and V.",
        "f16, q8, q7, q6, q5 or q4, or two names K,V such as q8,f16. Fewer bits leave room for more context.",
        ["", "f16", "q8", "q7", "q6", "q5", "q4"]
    )),
    // Memory.
    basic!(opt!(
        "ram",
        "--ram",
        "Model RAM budget",
        "Memory",
        Model,
        Size,
        "all machine RAM",
        "This model's share of the server RAM limit.",
        "The engine's total RAM limit is a server setting; this value is the model's part of it. The prompt cache and experts without a VRAM slot live here."
    )),
    basic!(opt!(
        "cache",
        "--cache",
        "Prompt cache directory",
        "Memory",
        Model,
        Path,
        "none",
        "Directory where Ares keeps computed prompt state.",
        "K and V and recurrent checkpoints are written here so a prompt can resume after an unload or restart. The directory may be shared by models."
    )),
    opt!(
        "cache-size",
        "--cache-size",
        "Prompt cache limit",
        "Memory",
        Model,
        Size,
        "32G",
        "The most the prompt-cache directory may take.",
        "At least 1G. What was used least recently goes first."
    ),
    opt!(
        "exclusive_vram",
        "exclusive-vram",
        "Exclusive VRAM cap",
        "Memory",
        Easy,
        Size,
        "inherit",
        "Restart Ares with this VRAM cap when this config is active.",
        "Ares accepts --vram only for the whole server, not per model. Setting this makes the config an exclusive profile: activating it unloads other models and restarts Ares with the cap. Leave empty to inherit the server cap."
    ),
    // Drafts and steps.
    basic!(opt!(
        "drafters",
        "--drafters",
        "Drafters",
        "Drafts and steps",
        Model,
        List,
        "model dependent",
        "Speculative drafters, separated by commas.",
        "mtp (the model's MTP block), none, or a drafter file (MTP or DFlash2, told apart by architecture). The n-gram drafter joins them, never alone."
    )),
    opt!(
        "draft-vocab",
        "--draft-vocab",
        "Draft vocabulary",
        "Drafts and steps",
        Model,
        Path,
        "all tokens",
        "Token ids the model drafters may propose.",
        "A file with one token id per line. A shorter list makes a draft cheaper. Only with a model drafter."
    ),
    opt!(
        "batch-size",
        "--batch-size",
        "Batch size",
        "Drafts and steps",
        Model,
        Number,
        "auto",
        "Most rows of prompt in one step while a prompt is read alone.",
        "Above ubatch-size only for Flash-Next, whose expert slots lend the room. At least 8."
    ),
    opt!(
        "ubatch-size",
        "--ubatch-size",
        "Micro-batch size",
        "Drafts and steps",
        Model,
        Number,
        "512 / auto",
        "Most rows of a step in the memory the model keeps for good.",
        "Also the size of a prompt piece while another request waits. At least 8."
    ),
    opt!(
        "window",
        "--window",
        "Draft window",
        "Drafts and steps",
        Model,
        Number,
        "8 / 4",
        "Most rows of one sequence's window: newest token plus drafts.",
        "The rows take VRAM (about 5 MiB a row for the 27B, for every sequence). Flash-Next takes at most 8."
    ),
    opt!(
        "expert-prune",
        "--expert-prune",
        "Expert pruning",
        "Drafts and steps",
        Model,
        Text,
        "off",
        "What to do with a Flash-Next expert that only the SSD holds.",
        "skip, router or similar:RANK, e.g. similar:8. Changes the output. Off by default."
    ),
    // Images.
    basic!(opt!(
        "mmproj",
        "--mmproj",
        "Image projector",
        "Images",
        Model,
        Path,
        "none",
        "The mmproj GGUF projector the model reads images through.",
        "Without it images are refused. Images arrive as data URLs; remote URLs are not fetched."
    )),
    select!(
        "mmproj-weights",
        "--mmproj-weights",
        "Projector weights",
        "Images",
        Model,
        "ram",
        "Where the projector's weights stay between images.",
        "ram: page-locked inside the RAM limit, uploaded for every new image. vram: about 0.9 GiB that the context gives up.",
        ["", "ram", "vram"]
    ),
    opt!(
        "image-max-tokens",
        "--image-max-tokens",
        "Max image tokens",
        "Images",
        Model,
        Number,
        "4096",
        "The most tokens one image becomes.",
        "8 to 4096. A larger image is shrunk to fit."
    ),
    // Prompts.
    opt!(
        "chat-var",
        "--chat-var",
        "Chat template variables",
        "Prompts",
        Model,
        ChatVar,
        "none",
        "Variables for the model's chat template.",
        "One NAME=VALUE per line, e.g. add_vision_id=true. May be given several times; the last value of a name wins."
    ),
    opt!(
        "chat-template-file",
        "--chat-template-file",
        "Chat template file",
        "Prompts",
        Model,
        Path,
        "model's template",
        "A Jinja chat template that replaces the model file's.",
        "Used for every conversation served by this model."
    ),
    // Scheduling.
    opt!(
        "queue",
        "--queue",
        "Queue limit",
        "Scheduling",
        Model,
        Number,
        "unlimited",
        "The most requests that may wait while parallel sequences run.",
        "One more is refused with 503 and Retry-After, unless a better-priority request displaces a waiting one."
    ),
    opt!(
        "generation-floor",
        "--generation-floor",
        "Generation floor",
        "Scheduling",
        Model,
        Number,
        "20",
        "Tokens/s every generating request keeps while a prompt is read beside it.",
        "0 reads prompts at once. A prompt gets the rest of the device time, and at least half."
    ),
    opt!(
        "watchdog",
        "--watchdog",
        "Watchdog",
        "Scheduling",
        Model,
        Number,
        "600",
        "Longest one step may take before the engine is considered stuck.",
        "On a stuck step the model is taken down and its requests end with the reason. 0 disables the watchdog."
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
        "on, off, or auto to leave it to the chat template.",
        ["", "on", "off", "auto"]
    )),
    select!(
        "reasoning-format",
        "--reasoning-format",
        "Thinking format",
        "Thinking",
        Model,
        "auto",
        "Where the thinking is returned.",
        "auto: reasoning_content, in streamed deltas too. none: the thinking stays in content.",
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
        "A reasoning level the chat template knows.",
        "For example low or medium; default leaves it to the template."
    ),
    opt!(
        "reasoning-preserve",
        "--reasoning-preserve",
        "Preserve thinking",
        "Thinking",
        Model,
        Toggle,
        "true",
        "Keep the thinking of earlier turns in the prompt.",
        "Must stay on for a conversation to continue from the prompt cache."
    ),
    // Sampling defaults.
    basic!(opt!(
        "temperature",
        "--temperature",
        "Temperature",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Sampling temperature; 0 picks the most probable token.",
        "A request's own temperature overrides this default."
    )),
    basic!(opt!(
        "top-k",
        "--top-k",
        "Top K",
        "Sampling defaults",
        Model,
        Number,
        "0",
        "Keep the N most probable tokens; 0 means all.",
        "A request's own top_k overrides this default."
    )),
    basic!(opt!(
        "top-p",
        "--top-p",
        "Top P",
        "Sampling defaults",
        Model,
        Float,
        "1",
        "Keep the most probable tokens that hold P of the probability.",
        "Above 0 and at most 1."
    )),
    basic!(opt!(
        "min-p",
        "--min-p",
        "Min P",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Drop tokens less than P times as probable as the best.",
        "From 0 to 1."
    )),
    opt!(
        "typical-p",
        "--typical-p",
        "Typical P",
        "Sampling defaults",
        Model,
        Float,
        "1",
        "Locally typical sampling; 1 is off.",
        "Above 0 and at most 1."
    ),
    opt!(
        "top-n-sigma",
        "--top-n-sigma",
        "Top N sigma",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Keep tokens within N standard deviations of the best logit.",
        "0 or less disables it."
    ),
    opt!(
        "xtc-probability",
        "--xtc-probability",
        "XTC probability",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Chance that the most probable tokens are removed by XTC.",
        "0 disables XTC; from 0 to 1."
    ),
    opt!(
        "xtc-threshold",
        "--xtc-threshold",
        "XTC threshold",
        "Sampling defaults",
        Model,
        Float,
        "0.1",
        "Probability from which a token counts as one of the most probable for XTC.",
        "From 0 to 1."
    ),
    opt!(
        "dynatemp-range",
        "--dynatemp-range",
        "Dynamic temperature range",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Temperature movement around the base temperature with entropy.",
        "0 disables it."
    ),
    opt!(
        "dynatemp-exponent",
        "--dynatemp-exponent",
        "Dynamic temperature exponent",
        "Sampling defaults",
        Model,
        Float,
        "1",
        "Exponent of the dynamic-temperature movement.",
        "From 0."
    ),
    opt!(
        "repeat-penalty",
        "--repeat-penalty",
        "Repeat penalty",
        "Sampling defaults",
        Model,
        Float,
        "1",
        "Lowers logits of tokens in the recent window by this factor.",
        "Above 0; 1 is off."
    ),
    basic!(opt!(
        "presence-penalty",
        "--presence-penalty",
        "Presence penalty",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Subtracted once from logits of tokens already present.",
        "From -2 to 2."
    )),
    opt!(
        "frequency-penalty",
        "--frequency-penalty",
        "Frequency penalty",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Subtracted from logits for every occurrence of a token.",
        "From -2 to 2."
    ),
    opt!(
        "repeat-last-n",
        "--repeat-last-n",
        "Penalty window",
        "Sampling defaults",
        Model,
        Number,
        "64",
        "How many recent tokens the repeat penalties look at.",
        "0 to 1024; 0 turns the penalties off."
    ),
    opt!(
        "dry-multiplier",
        "--dry-multiplier",
        "DRY multiplier",
        "Sampling defaults",
        Model,
        Float,
        "0",
        "Strength of the DRY repetition penalty.",
        "0 disables DRY."
    ),
    opt!(
        "dry-base",
        "--dry-base",
        "DRY base",
        "Sampling defaults",
        Model,
        Float,
        "1.75",
        "Base the DRY penalty grows by with the repeat length.",
        "From 0."
    ),
    opt!(
        "dry-allowed-length",
        "--dry-allowed-length",
        "DRY allowed length",
        "Sampling defaults",
        Model,
        Number,
        "2",
        "Longest repeat DRY lets pass.",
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
        "How many recent tokens DRY looks back on.",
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
        "Strings a DRY repeat does not reach across.",
        "A JSON array of strings."
    ),
    select!(
        "mirostat",
        "--mirostat",
        "Mirostat",
        "Sampling defaults",
        Model,
        "0",
        "Mirostat in place of the other samplers.",
        "0 off, 1 or 2.",
        ["", "0", "1", "2"]
    ),
    opt!(
        "mirostat-tau",
        "--mirostat-tau",
        "Mirostat tau",
        "Sampling defaults",
        Model,
        Float,
        "5",
        "Mirostat's target surprise.",
        "Above 0."
    ),
    opt!(
        "mirostat-eta",
        "--mirostat-eta",
        "Mirostat eta",
        "Sampling defaults",
        Model,
        Float,
        "0.1",
        "Mirostat's rate.",
        "From 0."
    ),
    opt!(
        "samplers",
        "--samplers",
        "Sampler order",
        "Sampling defaults",
        Model,
        Text,
        "penalties,dry,...",
        "The samplers that apply and their order.",
        "Names separated by commas. penalties and dry first and once each, at most 16 others."
    ),
    opt!(
        "seed",
        "--seed",
        "Seed",
        "Sampling defaults",
        Model,
        Number,
        "random per request",
        "Seed for requests that name none.",
        "A request asks for its own draw with seed -1."
    ),
    opt!(
        "reasoning-budget-tokens",
        "--reasoning-budget-tokens",
        "Thinking budget",
        "Sampling defaults",
        Model,
        Number,
        "none",
        "Most tokens a reply's thinking may take.",
        "When spent, the budget message and the end of thinking are written, then the answer."
    ),
    opt!(
        "reasoning-budget-message",
        "--reasoning-budget-message",
        "Budget message",
        "Sampling defaults",
        Model,
        Text,
        "none",
        "Text written before the end of thinking when its budget is spent.",
        "Only with reasoning-budget-tokens."
    ),
    // Reply length.
    basic!(opt!(
        "max-tokens",
        "--max-tokens",
        "Max reply tokens",
        "Reply length",
        Model,
        Number,
        "none",
        "Default limit of tokens for a request that names none.",
        "At least 1. A request's own max_tokens overrides it."
    )),
    opt!(
        "max-tokens-limit",
        "--max-tokens-limit",
        "Max reply limit",
        "Reply length",
        Model,
        Number,
        "none",
        "The most tokens any reply may have.",
        "A request that asks for more gets this limit; a request that names none gets max-tokens or this."
    ),
    // Server-wide options. These are shown in Settings, and read-only on the
    // config page.
    opt!(
        "host",
        "--host",
        "Listen host",
        "Server",
        Server,
        Text,
        "127.0.0.1",
        "Address Ares listens on.",
        "Easy-Ares binds Ares to loopback by default and proxies the public API."
    ),
    opt!(
        "port",
        "--port",
        "Listen port",
        "Server",
        Server,
        Number,
        "8000",
        "Port Ares listens on.",
        "Easy-Ares chooses an internal port and proxies to it."
    ),
    opt!(
        "timeout",
        "--timeout",
        "Client timeout",
        "Server",
        Server,
        Number,
        "600",
        "How long a client may take to send a request.",
        "A reply the engine takes long for is never cut."
    ),
    secret!(opt!(
        "api-key",
        "--api-key",
        "API keys",
        "Server",
        Server,
        Text,
        "none",
        "Keys a request must carry, separated by commas.",
        "Easy-Ares uses its own client key and injects it upstream."
    )),
    opt!(
        "api-key-file",
        "--api-key-file",
        "API key file",
        "Server",
        Server,
        Path,
        "none",
        "More keys, one per line.",
        "Lines beginning with # are comments."
    ),
    opt!(
        "allowed-hosts",
        "--allowed-hosts",
        "Allowed hosts",
        "Server",
        Server,
        Text,
        "local only",
        "Host header names Ares answers to besides local ones.",
        "A comma-separated list, or * for any name."
    ),
    opt!(
        "cors-origins",
        "--cors-origins",
        "CORS origins",
        "Server",
        Server,
        Text,
        "none",
        "Origins whose web pages may call Ares from a browser.",
        "A comma-separated list, or * for any origin."
    ),
    select!(
        "log-format",
        "--log-format",
        "Log format",
        "Server",
        Server,
        "text",
        "Log format for the Ares process.",
        "text for people, json for collectors.",
        ["", "text", "json"]
    ),
    opt!(
        "log-file",
        "--log-file",
        "Log file",
        "Server",
        Server,
        Path,
        "stderr",
        "Append Ares logs to this file.",
        "Easy-Ares also captures the log for the dashboard."
    ),
    opt!(
        "log-text",
        "--log-text",
        "Log prompt text",
        "Server",
        Server,
        Toggle,
        "false",
        "Include prompts and replies in the Ares log.",
        "Off by default for privacy."
    ),
    opt!(
        "vram",
        "--vram",
        "VRAM cap",
        "Server",
        Server,
        Size,
        "no cap",
        "The most VRAM Ares may hold on a device, all models together.",
        "One size for every device (10G), or per device (0:10G,1:11G). A config may override this with an exclusive cap."
    ),
];

pub fn find(key: &str) -> Option<&'static OptionSpec> {
    OPTIONS.iter().find(|o| o.key == key)
}

pub fn group_order() -> &'static [&'static str] {
    &[
        "Identity",
        "Placement",
        "Sequence state",
        "Memory",
        "Drafts and steps",
        "Images",
        "Prompts",
        "Scheduling",
        "Thinking",
        "Sampling defaults",
        "Reply length",
        "Server",
    ]
}

pub fn model_options() -> impl Iterator<Item = &'static OptionSpec> {
    OPTIONS
        .iter()
        .filter(|o| matches!(o.scope, Scope::Model | Scope::Preset | Scope::Easy))
}

pub fn server_options() -> impl Iterator<Item = &'static OptionSpec> {
    OPTIONS.iter().filter(|o| o.scope == Scope::Server)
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
    _ = key;
    Ok(())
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
/// information, or name a file of options that Easy-Ares never uses.
const NOT_OPTIONS: &[&str] = &["--help", "--version", "--config"];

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
    fn only_everyday_options_are_basic() {
        let mut basic: Vec<_> = OPTIONS
            .iter()
            .filter(|o| o.scope != Scope::Server && !o.advanced)
            .map(|o| o.key)
            .collect();
        basic.sort();
        assert_eq!(
            basic,
            [
                "cache",
                "context",
                "drafters",
                "kv",
                "max-tokens",
                "min-p",
                "mmproj",
                "model",
                "parallel",
                "presence-penalty",
                "ram",
                "reasoning",
                "temperature",
                "top-k",
                "top-p",
            ]
        );
        // Server options are edited in Settings and never hidden.
        assert!(server_options().all(|o| !o.advanced));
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
    fn model_options_cover_the_expected_groups() {
        assert!(model_options().any(|o| o.key == "context"));
        assert!(model_options().any(|o| o.key == "ram"));
        assert!(model_options().any(|o| o.key == "exclusive_vram"));
        assert!(server_options().any(|o| o.key == "vram"));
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
}
