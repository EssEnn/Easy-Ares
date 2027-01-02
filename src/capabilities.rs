//! Which Ares build is installed, and which options it accepts.
//!
//! A build is identified by the SHA-256 of its binary; `--version` gives the
//! version, commit and date for display. Its options come from
//! `ares --help-json` (Ares `9ff45848` and later, #325): the options as data.
//! An older build has no `--help-json`; its options come from parsing
//! `ares --help` (the format of Ares `0a8ffef`). Both parses are tolerant: an
//! entry or line they do not understand is a warning, never an error. See
//! `docs/ares-builds.md`.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Bump when the parser changes, so stored records are parsed again.
/// 2: `--help-json` first, with each option's scope; `--help` reads a
/// placeholder followed by one space.
/// 3: the architectures `--help-json` lists.
pub const PARSER_VERSION: u32 = 3;

/// Where a build's options were read from.
pub const SOURCE_JSON: &str = "help-json";
pub const SOURCE_TEXT: &str = "help";

/// One option of a build, as its `--help-json` (or `--help`) describes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Flag {
    /// Without dashes: `context`, `ubatch-size`.
    pub name: String,
    /// Without the dash: `ub`, `rea`.
    pub short: Option<String>,
    /// The off form of a switch: `no-reasoning-preserve`.
    pub negation: Option<String>,
    pub placeholder: Option<String>,
    /// path, number, float, size, list, choice, json or text.
    pub value: String,
    /// Takes no value.
    pub switch: bool,
    pub group: Option<String>,
    pub description: String,
    pub default: Option<String>,
    /// Exact choices from a placeholder such as `<on|off|auto>`.
    pub choices: Vec<String>,
    /// `word: explanation` lines of the description; hints, not enforced.
    pub choices_hint: Vec<String>,
    /// `command`, `server` or `model`, as `--help-json` says it; `None` from
    /// `--help`, which does not say it.
    #[serde(default)]
    pub scope: Option<String>,
    /// May be given several times (`--help-json` only).
    #[serde(default)]
    pub repeats: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Capabilities {
    pub build_id: String,
    pub parser_version: u32,
    /// `help-json` or `help`: what the options were read from.
    #[serde(default)]
    pub source: String,
    pub flags: BTreeMap<String, Flag>,
    /// Environment variables the closing notes of `--help` name (`RUST_LOG`,
    /// `ARES_LIBCUDA`): read by Ares but not options.
    pub env_vars: Vec<String>,
    /// The keys only a preset file has (`aliases`, `load-on-startup`,
    /// `idle-unload`), from `--help-json`.
    #[serde(default)]
    pub preset_keys: Vec<String>,
    /// The model architectures the build runs, from `--help-json`; empty for
    /// a build that does not list them.
    #[serde(default)]
    pub architectures: Vec<String>,
    pub parse_warnings: Vec<String>,
}

impl Capabilities {
    /// Whether the build checks a preset file without starting
    /// (`ares --check-preset`, with `--help-json` since `9ff45848`).
    pub fn checks_presets(&self) -> bool {
        self.flags.contains_key("check-preset")
    }

    /// The model architectures the build runs.
    pub fn architectures(&self) -> Vec<&str> {
        if self.architectures.is_empty() {
            return crate::companions::UNLISTED_ARCHITECTURES.to_vec();
        }
        self.architectures.iter().map(String::as_str).collect()
    }

    /// Whether the build runs models of `architecture`.
    pub fn runs(&self, architecture: &str) -> bool {
        self.architectures().contains(&architecture)
    }

    /// Whether the build has a default context of its own for some models
    /// (Ares 0.2 on), where older ones take the model's own.
    pub fn default_contexts(&self) -> bool {
        self.flags
            .get("context")
            .and_then(|flag| flag.default.as_deref())
            .is_some_and(|text| text.contains("default context"))
    }

    /// Whether `--name` takes `value`, as far as the build lists its choices.
    pub fn accepts_choice(&self, name: &str, value: &str) -> bool {
        self.find(name)
            .is_none_or(|f| f.choices.is_empty() || f.choices.iter().any(|c| c == value))
    }

    /// The option spelled `--name`, `--no-name` (its off form) or `-n`.
    pub fn find(&self, name: &str) -> Option<&Flag> {
        let name = name.trim_start_matches('-');
        self.flags.get(name).or_else(|| {
            self.flags
                .values()
                .find(|f| f.negation.as_deref() == Some(name) || f.short.as_deref() == Some(name))
        })
    }

    /// Whether the build takes `--name` (or `--no-name` as the off form).
    pub fn accepts(&self, name: &str) -> bool {
        let name = name.trim_start_matches('-');
        self.flags.contains_key(name)
            || self
                .flags
                .values()
                .any(|f| f.negation.as_deref() == Some(name) || f.short.as_deref() == Some(name))
    }
}

/// What makes one binary a build: its hash, and what it says it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BuildIdentity {
    /// The first 12 hex digits of the SHA-256.
    pub id: String,
    pub sha256: String,
    pub size: u64,
    pub path: String,
    pub raw_version: String,
    pub version: Option<String>,
    pub commit: Option<String>,
    pub date: Option<String>,
}

impl BuildIdentity {
    /// "Ares 0a8ffef (b3f1c2d4e5f6)", for messages.
    pub fn label(&self) -> String {
        let name = build_name(self.version.as_deref(), self.commit.as_deref());
        format!("Ares {name} ({})", self.id)
    }
}

/// A build and what it accepts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Build {
    pub identity: BuildIdentity,
    pub capabilities: Capabilities,
}

impl Build {
    /// The error for an option the build does not take.
    pub fn refuse(&self, what: &str) -> anyhow::Error {
        anyhow::anyhow!("{what} is not accepted by {}", self.identity.label())
    }
}

// ---------------------------------------------------------------------------
// Checks against a build

/// Flags Easy-Ares cannot run Ares without; a build lacking one is refused.
const REQUIRED: &[&str] = &["models-preset", "host", "port"];

/// The name Ares receives a configuration key under, or `None` when the key
/// is not an Ares option (Easy-Ares additions, preset-only keys).
pub fn ares_name(key: &str) -> Option<String> {
    use crate::options::{OPTIONS, Scope};
    match OPTIONS.iter().find(|o| o.key == key) {
        Some(spec) if matches!(spec.scope, Scope::Easy | Scope::Preset) => None,
        Some(spec) if spec.flag.starts_with("--") => {
            Some(spec.flag.trim_start_matches('-').to_owned())
        }
        Some(_) => None,
        None => Some(key.to_owned()),
    }
}

/// The options of a configuration that the build does not take.
pub fn unsupported_options(config: &crate::store::Config, build: &Build) -> Vec<String> {
    config
        .options
        .keys()
        .filter(|key| ares_name(key).is_some_and(|name| !build.capabilities.accepts(&name)))
        .cloned()
        .collect()
}

/// Refuses a configuration with an option the build does not take, naming
/// every such option and the build.
pub fn check_config(config: &crate::store::Config, build: &Build) -> Result<()> {
    let missing = unsupported_options(config, build);
    if missing.is_empty() {
        return Ok(());
    }
    let list = missing
        .iter()
        .map(|k| format!("'{k}'"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(build.refuse(&format!(
        "configuration '{}': option{} {list}",
        config.id,
        if missing.len() == 1 { "" } else { "s" }
    )))
}

/// Refuses Ares command-line arguments the build does not take: the server
/// flags Easy-Ares sets and the user's extra arguments. A value never starts
/// with a letter after one dash, so `-1` passes as a value.
pub fn check_args(args: &[String], build: &Build) -> Result<()> {
    for required in REQUIRED {
        if !build.capabilities.accepts(required) {
            anyhow::bail!(
                "{} cannot run under Easy-Ares: it does not take --{required}",
                build.identity.label()
            );
        }
    }
    let mut missing = Vec::new();
    for arg in args {
        let name = if let Some(long) = arg.strip_prefix("--") {
            long.split('=').next().unwrap_or(long)
        } else if let Some(short) = arg.strip_prefix('-') {
            if !short.starts_with(|c: char| c.is_ascii_alphabetic()) {
                continue;
            }
            short
        } else {
            continue;
        };
        if !build.capabilities.accepts(name) && !missing.contains(&arg.as_str()) {
            missing.push(arg.as_str());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(build.refuse(&format!(
        "the command-line option{} {}",
        if missing.len() == 1 { "" } else { "s" },
        missing.join(", ")
    )))
}

/// The arguments of a start that hold for every model (`scope = "model"` in
/// `--help-json`), each with its value: what `ares --check-preset` is given,
/// since a model's options on the command line count for the check as for a
/// start. Server and command options are left out: the check does not use
/// them, and some read a file at once (`--api-key-file`) that an apply
/// writes only later.
pub fn model_args(args: &[String], caps: &Capabilities) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let Some(spelled) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            continue;
        };
        let (name, inline) = match spelled.split_once('=') {
            Some((name, _)) => (name, true),
            None => (spelled, false),
        };
        let Some(flag) = caps.find(name) else {
            continue;
        };
        let takes_value = !inline && !flag.switch && flag.negation.as_deref() != Some(name);
        let value = if takes_value { rest.next() } else { None };
        if flag.scope.as_deref() == Some("model") {
            out.push(arg.clone());
            out.extend(value.cloned());
        }
    }
    out
}

/// `ARES_*` variables in the settings that name no option of the build.
pub fn unknown_env(env: &BTreeMap<String, String>, build: &Build) -> Vec<String> {
    env.keys()
        .filter(|key| {
            key.strip_prefix("ARES_").is_some_and(|name| {
                let option = name.to_ascii_lowercase().replace('_', "-");
                !build.capabilities.accepts(&option)
                    && !build.capabilities.env_vars.iter().any(|v| v == *key)
            })
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// --version

/// `ares v0.1.0 (3f2a1bc, 2026-12-29)` for a release and
/// `ares 3f2a1bc (2026-12-29)` for any other build → version, commit, date.
/// Each part is optional; anything else is kept only as the raw string.
pub fn parse_version(raw: &str) -> (Option<String>, Option<String>, Option<String>) {
    let raw = raw.trim();
    let is_commit = |text: &str| text.len() >= 7 && text.chars().all(|c| c.is_ascii_hexdigit());
    let mut version = raw.split_whitespace().nth(1).map(str::to_owned);
    let inside = raw
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(inside, _)| inside);
    let mut commit = None;
    let mut date = None;
    for part in inside.into_iter().flat_map(|s| s.split(',')).map(str::trim) {
        if is_commit(part) {
            commit = Some(part.to_owned());
        } else if part.len() == 10 && part.chars().filter(|c| *c == '-').count() == 2 {
            date = Some(part.to_owned());
        }
    }
    if commit.is_none() {
        commit = version.take_if(|v| is_commit(v));
    }
    (version, commit, date)
}

/// What to call a build: a release by its version (`v0.1.0`), any other by its
/// commit.
pub fn build_name(version: Option<&str>, commit: Option<&str>) -> String {
    version
        .filter(|v| v.starts_with('v'))
        .or(commit)
        .or(version)
        .unwrap_or("build")
        .to_owned()
}

// ---------------------------------------------------------------------------
// --help

fn value_kind(placeholder: &str) -> &'static str {
    match placeholder {
        p if p.contains('|') => "choice",
        "PATH" | "FILE" | "DIR" => "path",
        "N" | "ROWS" | "TOKENS" | "SECONDS" | "PORT" => "number",
        "P" | "T" | "E" | "R" | "TOKENS/S" => "float",
        "SIZE" => "size",
        "LIST" | "KEYS" => "list",
        "JSON" => "json",
        _ => "text",
    }
}

/// Splits an option line into its flags part and the start of its
/// description: they are separated by two or more spaces, or by one after a
/// placeholder whose flags fill the column (`--allowed-hosts <LIST> Names`).
fn split_spec(trimmed: &str) -> (&str, &str) {
    let wide = trimmed.find("  ");
    let after_placeholder = trimmed.find("> ").map(|i| i + 1);
    match (wide, after_placeholder) {
        (Some(a), Some(b)) => {
            let i = a.min(b);
            (&trimmed[..i], trimmed[i..].trim_start())
        }
        (Some(i), None) | (None, Some(i)) => (&trimmed[..i], trimmed[i..].trim_start()),
        (None, None) => (trimmed, ""),
    }
}

fn parse_spec(spec: &str) -> Option<Flag> {
    let mut flag = Flag::default();
    for item in spec.split(", ").map(str::trim) {
        let (name, placeholder) = match item.split_once(' ') {
            Some((n, p)) => (n, Some(p.trim())),
            None => (item, None),
        };
        if let Some(long) = name.strip_prefix("--") {
            if flag.name.is_empty() {
                flag.name = long.to_owned();
                if let Some(p) = placeholder {
                    let p = p.trim_start_matches('<').trim_end_matches('>');
                    flag.value = value_kind(p).into();
                    if p.contains('|') {
                        flag.choices = p.split('|').map(str::to_owned).collect();
                    }
                    flag.placeholder = Some(p.to_owned());
                }
            } else if long.strip_prefix("no-") == Some(flag.name.as_str()) {
                flag.negation = Some(long.to_owned());
            }
        } else if let Some(short) = name.strip_prefix('-') {
            flag.short = Some(short.to_owned());
        }
    }
    if flag.name.is_empty() {
        return None;
    }
    flag.switch = flag.placeholder.is_none();
    if flag.switch {
        flag.value = "switch".into();
    }
    Some(flag)
}

/// `single: one device holds the model` → `single`.
fn choice_hint(line: &str) -> Option<&str> {
    let (word, _) = line.split_once(": ")?;
    (!word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    .then_some(word)
}

fn finish(caps: &mut Capabilities, current: Option<(Flag, Vec<String>)>) {
    let Some((mut flag, lines)) = current else {
        return;
    };
    let default = describe(&mut flag, &lines);
    flag.default = default;
    caps.flags.insert(flag.name.clone(), flag);
}

/// Sets the description and choice hints of `flag` from the lines of its
/// help, and returns the default the text states at its end, if any.
fn describe(flag: &mut Flag, lines: &[String]) -> Option<String> {
    flag.choices_hint = lines
        .iter()
        .filter_map(|l| choice_hint(l))
        .map(str::to_owned)
        .collect();
    let mut text = lines.join(" ");
    let mut default = None;
    if text.ends_with(']')
        && let Some(i) = text.rfind("[default: ")
    {
        default = Some(text[i + 10..text.len() - 1].trim().to_owned());
        text.truncate(i);
    }
    flag.description = text.trim().to_owned();
    default
}

/// A group heading as a label: its first sentence, without the full stop.
fn group_label(heading: &str) -> String {
    let label = heading.split(". ").next().unwrap_or(heading);
    label.trim().trim_end_matches('.').to_owned()
}

/// Parses `ares --help`. Only what follows `OPTIONS:` is read: option lines
/// (indented 4 or 8 spaces, starting with `-`), their continuation lines,
/// group headings (indented exactly 4 spaces), and the closing notes at
/// column 0, which name environment variables that are not options.
pub fn parse_help(text: &str) -> Capabilities {
    let mut caps = Capabilities {
        parser_version: PARSER_VERSION,
        source: SOURCE_TEXT.into(),
        ..Default::default()
    };
    let mut in_options = false;
    let mut closing = false;
    let mut group: Option<String> = None;
    let mut heading: Vec<String> = Vec::new();
    let mut current: Option<(Flag, Vec<String>)> = None;
    for (number, line) in text.lines().enumerate() {
        if !in_options {
            in_options = line.trim_end() == "OPTIONS:";
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 || closing {
            finish(&mut caps, current.take());
            closing = true;
            for word in trimmed.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                if word.contains('_')
                    && word
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                    && !caps.env_vars.iter().any(|v| v == word)
                {
                    caps.env_vars.push(word.to_owned());
                }
            }
            continue;
        }
        if trimmed.starts_with('-') && indent <= 8 {
            finish(&mut caps, current.take());
            if !heading.is_empty() {
                group = Some(group_label(&heading.join(" ")));
                heading.clear();
            }
            let (spec, first) = split_spec(trimmed);
            match parse_spec(spec) {
                Some(mut flag) => {
                    flag.group = group.clone();
                    let lines = if first.is_empty() {
                        Vec::new()
                    } else {
                        vec![first.to_owned()]
                    };
                    current = Some((flag, lines));
                }
                None => caps
                    .parse_warnings
                    .push(format!("line {}: no --option in {trimmed:?}", number + 1)),
            }
        } else if indent == 4 {
            finish(&mut caps, current.take());
            heading.push(trimmed.to_owned());
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(trimmed.to_owned());
        } else {
            caps.parse_warnings.push(format!(
                "line {}: text outside an option: {trimmed:?}",
                number + 1
            ));
        }
    }
    finish(&mut caps, current.take());
    if !in_options {
        caps.parse_warnings
            .push("no OPTIONS: section; is this the help of Ares?".into());
    }
    caps
}

// ---------------------------------------------------------------------------
// --help-json

/// A string field of a `--help-json` entry; null, missing or not a string
/// is `None`.
fn text_field(entry: &serde_json::Value, field: &str) -> Option<String> {
    entry
        .get(field)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// One entry of `options` as a [`Flag`]; `None` when it has no `--flag`.
fn json_flag(entry: &serde_json::Value) -> Option<Flag> {
    let name = text_field(entry, "flag")?
        .strip_prefix("--")
        .filter(|n| !n.is_empty())?
        .to_owned();
    let kind = text_field(entry, "kind").unwrap_or_else(|| "text".into());
    let mut flag = Flag {
        name,
        short: text_field(entry, "short").map(|s| s.trim_start_matches('-').to_owned()),
        negation: text_field(entry, "off").map(|s| s.trim_start_matches('-').to_owned()),
        placeholder: text_field(entry, "value")
            .map(|v| v.trim_start_matches('<').trim_end_matches('>').to_owned()),
        switch: kind == "switch",
        value: kind,
        group: text_field(entry, "group").map(|g| group_label(&g)),
        choices: entry
            .get("choices")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|c| c.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        scope: text_field(entry, "scope"),
        repeats: entry
            .get("repeats")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        ..Flag::default()
    };
    let help = text_field(entry, "help").unwrap_or_default();
    let lines: Vec<String> = help.lines().map(|l| l.trim().to_owned()).collect();
    let stated = describe(&mut flag, &lines);
    flag.default = text_field(entry, "default").or(stated);
    Some(flag)
}

/// Parses `ares --help-json`: `options` (one object per option) and
/// `preset_keys`. Fields it does not know are ignored and an entry it cannot
/// read is a warning, so a newer Ares never breaks the parse. An error only
/// when the text is not that document at all; the caller then reads
/// `--help`.
pub fn parse_help_json(text: &str) -> Result<Capabilities> {
    let document: serde_json::Value =
        serde_json::from_str(text).context("--help-json is not JSON")?;
    let options = document
        .get("options")
        .and_then(serde_json::Value::as_array)
        .context("--help-json has no list of options")?;
    let mut caps = Capabilities {
        parser_version: PARSER_VERSION,
        source: SOURCE_JSON.into(),
        ..Default::default()
    };
    // `group` is set on the option that opens a group; the options after it,
    // in the order of the help, belong to it too.
    let mut group: Option<String> = None;
    for (index, entry) in options.iter().enumerate() {
        match json_flag(entry) {
            Some(mut flag) => {
                match &flag.group {
                    Some(opened) => group = Some(opened.clone()),
                    None => flag.group = group.clone(),
                }
                caps.flags.insert(flag.name.clone(), flag);
            }
            None => caps
                .parse_warnings
                .push(format!("options[{index}]: no --flag in {entry}")),
        }
    }
    caps.preset_keys = document
        .get("preset_keys")
        .and_then(serde_json::Value::as_array)
        .map(|keys| keys.iter().filter_map(|k| text_field(k, "key")).collect())
        .unwrap_or_default();
    caps.architectures = document
        .get("architectures")
        .and_then(serde_json::Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(|n| n.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if caps.flags.is_empty() {
        anyhow::bail!("--help-json lists no options");
    }
    Ok(caps)
}

// ---------------------------------------------------------------------------
// Probing a binary, with caches

/// Hashing 115 MB on every request is wasteful: keep results per file,
/// keyed by size, modification time and inode.
type Stamp = (u64, u64, u64);
type BuildCache = HashMap<PathBuf, (Stamp, Arc<Build>)>;
static BUILDS: Mutex<Option<BuildCache>> = Mutex::new(None);

fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.mtime() as u64, meta.ino()))
}

/// SHA-256 of a file, streamed. Blocking.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn stored_record(dir: &Path, id: &str) -> Option<Capabilities> {
    let text = std::fs::read_to_string(dir.join(format!("{id}.json"))).ok()?;
    let caps: Capabilities = serde_json::from_str(&text).ok()?;
    (caps.parser_version == PARSER_VERSION).then_some(caps)
}

fn store_record(
    dir: &Path,
    id: &str,
    help: Option<&str>,
    json: Option<&str>,
    caps: &Capabilities,
) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    if let Some(help) = help {
        crate::util::atomic_write(&dir.join(format!("{id}.help.txt")), help.as_bytes())?;
    }
    if let Some(json) = json {
        crate::util::atomic_write(&dir.join(format!("{id}.help.json")), json.as_bytes())?;
    }
    crate::util::atomic_write(
        &dir.join(format!("{id}.json")),
        serde_json::to_string_pretty(caps)?.as_bytes(),
    )?;
    Ok(())
}

/// What a build accepts, read from the build: `--help-json` when it has it,
/// else `--help`. With `--help-json`, `--help` is still read for its closing
/// notes (the environment variables that are not options) and kept as the
/// record of the build; it failing then costs only those notes. Returns the
/// capabilities and the raw `--help` and `--help-json` texts.
async fn read_capabilities(
    binary: &str,
    working_dir: &str,
) -> Result<(Capabilities, Option<String>, Option<String>)> {
    let timeout = crate::ares::PROBE_TIMEOUT;
    let from_json = match crate::ares::help_json(binary, working_dir, timeout).await {
        Ok(json) => match parse_help_json(&json) {
            Ok(caps) => Some((caps, json)),
            Err(error) => {
                tracing::warn!("{binary}: {error:#}; reading --help instead");
                None
            }
        },
        // An older build: "unknown option '--help-json'".
        Err(error) => {
            tracing::debug!("{binary} has no --help-json: {error:#}");
            None
        }
    };
    match from_json {
        Some((mut caps, json)) => {
            let help = crate::ares::help_text(binary, working_dir, timeout).await;
            match &help {
                Ok(help) => caps.env_vars = parse_help(help).env_vars,
                Err(error) => caps.parse_warnings.push(format!(
                    "--help failed, so its notes are missing: {error:#}"
                )),
            }
            Ok((caps, help.ok(), Some(json)))
        }
        None => {
            let help = crate::ares::help_text(binary, working_dir, timeout).await?;
            Ok((parse_help(&help), Some(help), None))
        }
    }
}

/// The build at `binary` and what it accepts. The hash and the parsed
/// options are cached in memory and in `<state>/capabilities/`, so a binary
/// is run for `--help-json` and `--help` once per build.
pub async fn probe(binary: &str, working_dir: &str, state_dir: &Path) -> Result<Arc<Build>> {
    let path = crate::util::which(binary)
        .ok_or_else(|| anyhow::anyhow!("Ares binary not found or not executable: {binary}"))?;
    let current = stamp(&path).context("reading the Ares binary")?;
    if let Some((s, build)) = BUILDS.lock().unwrap().as_ref().and_then(|m| m.get(&path))
        && *s == current
    {
        return Ok(build.clone());
    }
    let hash_path = path.clone();
    let sha256 = tokio::task::spawn_blocking(move || sha256_file(&hash_path))
        .await
        .context("hashing the Ares binary")?
        .with_context(|| format!("hashing {}", path.display()))?;
    let id = sha256[..12].to_owned();
    let version = crate::ares::validate_binary(binary, working_dir).await?;
    let (v, commit, date) = parse_version(&version.raw);
    let identity = BuildIdentity {
        id: id.clone(),
        sha256,
        size: current.0,
        path: path.to_string_lossy().into_owned(),
        raw_version: version.raw,
        version: v,
        commit,
        date,
    };
    let dir = state_dir.join("capabilities");
    let capabilities = match stored_record(&dir, &id) {
        Some(caps) => caps,
        None => {
            let (mut caps, help, json) = read_capabilities(binary, working_dir).await?;
            caps.build_id = id.clone();
            if let Err(error) = store_record(&dir, &id, help.as_deref(), json.as_deref(), &caps) {
                tracing::warn!("could not keep the capabilities of {id}: {error:#}");
            }
            caps
        }
    };
    let build = Arc::new(Build {
        identity,
        capabilities,
    });
    BUILDS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(path, (current, build.clone()));
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELP: &str = include_str!("../tests/fixtures/ares-help/0a8ffef.txt");

    #[test]
    fn version_parts_are_optional() {
        assert_eq!(
            parse_version("ares 0.0.1 (0a8ffef, 2026-11-28)"),
            (
                Some("0.0.1".into()),
                Some("0a8ffef".into()),
                Some("2026-11-28".into())
            )
        );
        assert_eq!(
            parse_version("ares 0.0.1-fake (easy-ares test fixture, 2026-01-01)"),
            (Some("0.0.1-fake".into()), None, Some("2026-01-01".into()))
        );
        assert_eq!(parse_version("ares"), (None, None, None));
        // A release, and a build of any other commit (Ares #478).
        let (version, commit, date) = parse_version("ares v0.1.2 (a202083d, 2027-01-01)");
        assert_eq!(build_name(version.as_deref(), commit.as_deref()), "v0.1.2");
        assert_eq!(commit.as_deref(), Some("a202083d"));
        assert_eq!(date.as_deref(), Some("2027-01-01"));
        assert_eq!(
            parse_version("ares 627bb15 (2026-12-29)"),
            (None, Some("627bb15".into()), Some("2026-12-29".into()))
        );
    }

    /// The catalog describes every option of the Ares it is made for, and
    /// none that Ares does not have.
    #[test]
    fn the_catalog_covers_the_ares_it_is_made_for() {
        assert!(crate::ares::TESTED_ARES_COMMIT.starts_with("a202083d"));
        let report = crate::options::flag_coverage(HELP_TEXT, crate::preset::MANAGED_FLAGS);
        assert_eq!(report["missing_from_catalog"], serde_json::json!([]));
        assert_eq!(report["not_in_this_build"], serde_json::json!([]));
    }

    /// The next Ares, from its branch dev/0.2 (`dd59edd`): the catalog has
    /// every option of it, and a migration for the one that is gone.
    #[test]
    fn the_catalog_covers_the_next_ares() {
        let help = include_str!("../tests/fixtures/ares-help/dev-0.2.txt");
        let report = crate::options::flag_coverage(help, crate::preset::MANAGED_FLAGS);
        assert_eq!(report["missing_from_catalog"], serde_json::json!([]));
        assert_eq!(
            report["not_in_this_build"],
            serde_json::json!(["--mtp-window"])
        );
        assert!(
            crate::options::OPTION_CHANGES
                .iter()
                .any(|c| c.key == "mtp-window" && c.kind == crate::options::ChangeKind::Removed)
        );

        let next =
            parse_help_json(include_str!("../tests/fixtures/ares-help/dev-0.2.json")).unwrap();
        let released = parse_help_json(HELP_JSON).unwrap();
        assert!(next.parse_warnings.is_empty(), "{:?}", next.parse_warnings);
        // What tells the two apart.
        assert!(next.runs("nemochonk") && !released.runs("nemochonk"));
        assert!(next.runs("qwen35") && released.runs("qwen35"));
        assert!(next.default_contexts() && !released.default_contexts());
        assert!(next.accepts_choice("backend", "hip"));
        assert!(!released.accepts_choice("backend", "hip"));
        assert!(released.accepts_choice("backend", "cuda"));
        // A build that lists no architectures runs those of before 0.1.1.
        let old = parse_help(HELP);
        assert!(old.runs("muse-glimmer") && !old.runs("nemochonk"));
        assert!(!old.default_contexts());
    }

    #[test]
    fn the_real_help_parses_without_warnings() {
        let caps = parse_help(HELP);
        assert!(caps.parse_warnings.is_empty(), "{:?}", caps.parse_warnings);
        assert_eq!(caps.flags.len(), 71);
        assert_eq!(caps.env_vars, ["RUST_LOG", "ARES_LIBCUDA"]);

        let context = &caps.flags["context"];
        assert_eq!(context.value, "number");
        assert_eq!(context.group.as_deref(), Some("Sequence state"));

        // A short form of several letters, and choices in the placeholder.
        let reasoning = &caps.flags["reasoning"];
        assert_eq!(reasoning.short.as_deref(), Some("rea"));
        assert_eq!(reasoning.choices, ["on", "off", "auto"]);
        assert!(!reasoning.description.is_empty());
        assert_eq!(caps.flags["ubatch-size"].short.as_deref(), Some("ub"));

        // A switch with an off form, and a switch without a default.
        let preserve = &caps.flags["reasoning-preserve"];
        assert!(preserve.switch);
        assert_eq!(preserve.negation.as_deref(), Some("no-reasoning-preserve"));
        assert!(caps.flags["log-text"].switch);
        assert!(caps.accepts("--no-reasoning-preserve"));

        // Defaults, also when wrapped across lines.
        assert_eq!(caps.flags["host"].default.as_deref(), Some("127.0.0.1"));
        assert_eq!(caps.flags["port"].default.as_deref(), Some("8000"));
        assert_eq!(caps.flags["timeout"].default.as_deref(), Some("600"));

        // `word: explanation` lines are choice hints.
        assert_eq!(
            caps.flags["split"].choices_hint,
            ["single", "tensor", "layer"]
        );
        assert_eq!(caps.flags["vram"].value, "size");
        assert!(!caps.accepts("--kv-swap"));
    }

    const HELP_JSON: &str = include_str!("../tests/fixtures/ares-help/v0.1.2.json");
    const HELP_TEXT: &str = include_str!("../tests/fixtures/ares-help/v0.1.2.txt");

    #[test]
    fn the_help_json_parses() {
        let caps = parse_help_json(HELP_JSON).unwrap();
        assert!(caps.parse_warnings.is_empty(), "{:?}", caps.parse_warnings);
        assert_eq!(caps.source, SOURCE_JSON);
        assert_eq!(caps.flags.len(), 93);
        assert_eq!(
            caps.preset_keys,
            ["aliases", "load-on-startup", "idle-unload"]
        );
        assert!(caps.checks_presets());

        let context = &caps.flags["context"];
        assert_eq!(context.value, "number");
        assert_eq!(context.placeholder.as_deref(), Some("TOKENS"));
        assert_eq!(context.scope.as_deref(), Some("model"));
        assert_eq!(context.group.as_deref(), Some("Sequence state"));
        assert!(
            context
                .default
                .as_deref()
                .unwrap()
                .starts_with("the model's own context")
        );
        // The default is a field of its own, not part of the description.
        assert!(!context.description.contains("[default:"));

        let reasoning = &caps.flags["reasoning"];
        assert_eq!(reasoning.short.as_deref(), Some("rea"));
        assert_eq!(reasoning.choices, ["on", "off", "auto"]);
        assert_eq!(caps.flags["ubatch-size"].short.as_deref(), Some("ub"));
        // Choices the placeholder does not list come from `choices`.
        assert_eq!(caps.flags["split"].choices, ["single", "tensor", "layer"]);

        let preserve = &caps.flags["reasoning-preserve"];
        assert!(preserve.switch);
        assert_eq!(preserve.negation.as_deref(), Some("no-reasoning-preserve"));
        assert!(caps.accepts("--no-reasoning-preserve"));
        assert!(caps.flags["chat-var"].repeats);

        // What a start's command line gives --check-preset: the model's
        // options with their values, a value that looks like a flag too.
        let args: Vec<String> = [
            "--models-preset",
            "/p.ini",
            "--host",
            "127.0.0.1",
            "--ram",
            "40G",
            "--vram",
            "14.8G",
            "--api-key-file",
            "/keys",
            "--seed",
            "-1",
            "-ub=512",
            "--no-reasoning-preserve",
            "--log-text",
            "--unknown",
            "x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            model_args(&args, &caps),
            [
                "--ram",
                "40G",
                "--seed",
                "-1",
                "-ub=512",
                "--no-reasoning-preserve"
            ]
        );

        // Scope: what `--check-preset` is given from a start's command line.
        for (name, scope) in [("ram", "model"), ("vram", "server")] {
            assert_eq!(caps.flags[name].scope.as_deref(), Some(scope), "{name}");
        }
        assert_eq!(caps.flags["port"].scope.as_deref(), Some("server"));
        assert_eq!(caps.flags["port"].default.as_deref(), Some("8000"));
        assert_eq!(caps.flags["config"].scope.as_deref(), Some("command"));

        // An option inherits the group the one before it opened.
        assert_eq!(
            caps.flags["reasoning-preserve"].group,
            caps.flags["reasoning"].group
        );
    }

    /// The same build read both ways: `--help-json` gives every option
    /// `--help` gives, with the same spellings.
    #[test]
    fn the_help_json_agrees_with_the_help_of_the_same_build() {
        let json = parse_help_json(HELP_JSON).unwrap();
        let text = parse_help(HELP_TEXT);
        assert!(text.parse_warnings.is_empty(), "{:?}", text.parse_warnings);
        assert_eq!(
            json.flags.keys().collect::<Vec<_>>(),
            text.flags.keys().collect::<Vec<_>>()
        );
        for (name, from_text) in &text.flags {
            let from_json = &json.flags[name];
            assert_eq!(from_json.short, from_text.short, "{name}");
            assert_eq!(from_json.negation, from_text.negation, "{name}");
            assert_eq!(from_json.switch, from_text.switch, "{name}");
            assert_eq!(from_json.placeholder, from_text.placeholder, "{name}");
            for choice in &from_text.choices {
                assert!(from_json.choices.contains(choice), "{name}: {choice}");
            }
        }
        assert!(text.checks_presets(), "the text names --check-preset too");
        // The text has no scopes: nothing is passed to --check-preset from it.
        assert!(text.flags["ram"].scope.is_none());
    }

    #[test]
    fn help_json_that_is_not_the_document_is_an_error_and_odd_entries_are_warnings() {
        // An older build answers --help-json with an error, not JSON.
        assert!(parse_help_json("error: unknown option '--help-json'").is_err());
        assert!(parse_help_json("{}").is_err());
        assert!(parse_help_json(r#"{"options": []}"#).is_err());
        // Unknown fields are ignored; an entry without a flag is a warning.
        let caps = parse_help_json(
            r#"{"options": [
                {"flag": "--context", "kind": "number", "scope": "model", "new": 1},
                {"key": "orphan"},
                {"flag": "--quiet", "kind": "switch", "choices": null}
            ]}"#,
        )
        .unwrap();
        assert_eq!(caps.flags.len(), 2);
        assert_eq!(caps.parse_warnings.len(), 1);
        assert!(caps.flags["quiet"].switch);
        assert!(!caps.checks_presets());
    }

    /// A build without --help-json is read from --help; one with it from
    /// --help-json, and both texts are kept beside the record.
    #[tokio::test]
    async fn probe_reads_help_json_and_falls_back_to_help() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("easy-ares-caps-{}", crate::util::random_token()));
        std::fs::create_dir_all(&dir).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let script = |name: &str, with_json: bool| {
            let path = dir.join(name);
            let json = if with_json {
                format!(
                    "--help-json) cat '{}' ;;",
                    fixtures.join("ares-help/v0.1.2.json").display()
                )
            } else {
                "--help-json) echo \"error: unknown option '--help-json'\" >&2; exit 2 ;;"
                    .to_owned()
            };
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\n# {name}\ncase \"$1\" in\n\
                     --version) echo 'ares 0.0.1 (abcdef1, 2026-12-19)' ;;\n\
                     --help) cat '{}' ;;\n{json}\n*) exit 3 ;;\nesac\n",
                    fixtures.join("ares-help/v0.1.2.txt").display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().into_owned()
        };
        let state = dir.join("state");

        let new = probe(&script("new", true), "", &state).await.unwrap();
        assert_eq!(new.capabilities.source, SOURCE_JSON);
        assert!(new.capabilities.checks_presets());
        assert_eq!(new.capabilities.env_vars, ["RUST_LOG", "ARES_LIBCUDA"]);
        let records = state.join("capabilities");
        let id = &new.identity.id;
        assert!(records.join(format!("{id}.help.json")).is_file());
        assert!(records.join(format!("{id}.help.txt")).is_file());
        assert_eq!(
            stored_record(&records, id).unwrap(),
            new.capabilities,
            "kept for the next start"
        );

        let old = probe(&script("old", false), "", &state).await.unwrap();
        assert_eq!(old.capabilities.source, SOURCE_TEXT);
        assert_eq!(old.capabilities.flags.len(), new.capabilities.flags.len());
        assert!(old.capabilities.flags["context"].scope.is_none());
        let id = &old.identity.id;
        assert!(!records.join(format!("{id}.help.json")).exists());
        assert!(records.join(format!("{id}.help.txt")).is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn build_without(dropped: &[&str]) -> Build {
        let mut capabilities = parse_help(HELP);
        for name in dropped {
            capabilities.flags.remove(*name);
        }
        Build {
            identity: BuildIdentity {
                id: "b3f1c2d4e5f6".into(),
                commit: Some("29c277e".into()),
                ..Default::default()
            },
            capabilities,
        }
    }

    #[test]
    fn arguments_are_checked_against_the_build() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let full = build_without(&[]);
        let start = args(&[
            "--models-preset",
            "/p.ini",
            "--host",
            "127.0.0.1",
            "--port",
            "18000",
            "--vram",
            "14.8G",
            "-ub",
            "512",
            "--seed",
            "-1",
        ]);
        assert!(check_args(&start, &full).is_ok());

        // The older build without --vram: refused, naming the flag and build.
        let old = build_without(&["vram"]);
        let error = check_args(&start, &old).unwrap_err().to_string();
        assert_eq!(
            error,
            "the command-line option --vram is not accepted by Ares 29c277e (b3f1c2d4e5f6)"
        );

        // A build without a flag Easy-Ares cannot do without is refused outright.
        let error = check_args(&start, &build_without(&["models-preset"])).unwrap_err();
        assert!(error.to_string().contains("cannot run under Easy-Ares"));
    }

    #[test]
    fn configuration_options_are_checked_against_the_build() {
        let mut config = crate::store::Config {
            id: "q4".into(),
            ..Default::default()
        };
        config.options.insert("kv".into(), serde_json::json!("q4"));
        config
            .options
            .insert("context".into(), serde_json::json!(32768));
        assert!(check_config(&config, &build_without(&[])).is_ok());
        let error = check_config(&config, &build_without(&["kv"])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "configuration 'q4': option 'kv' is not accepted by Ares 29c277e (b3f1c2d4e5f6)"
        );
    }
}
