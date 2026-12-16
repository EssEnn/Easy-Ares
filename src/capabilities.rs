//! Which Ares build is installed, and which options it accepts.
//!
//! A build is identified by the SHA-256 of its binary; `--version` gives the
//! version, commit and date for display. Its options come from parsing
//! `ares --help` (the format of Ares `0a8ffef`). The parse is tolerant: a line
//! it does not understand is a warning, never an error. See
//! `docs/ares-builds.md`, sections 6 and 7.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Bump when the parser changes, so stored records are parsed again.
pub const PARSER_VERSION: u32 = 1;

/// One option of a build, as its `--help` describes it.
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
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Capabilities {
    pub build_id: String,
    pub parser_version: u32,
    pub flags: BTreeMap<String, Flag>,
    /// Environment variables the closing notes name (`RUST_LOG`,
    /// `ARES_LIBCUDA`): read by Ares but not options.
    pub env_vars: Vec<String>,
    pub parse_warnings: Vec<String>,
}

impl Capabilities {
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
        let name = self
            .commit
            .clone()
            .or_else(|| self.version.clone())
            .unwrap_or_else(|| "build".into());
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

/// `ares 0.0.1 (0a8ffef, 2026-11-28)` → version, commit, date. Each part is
/// optional; anything else is kept only as the raw string.
pub fn parse_version(raw: &str) -> (Option<String>, Option<String>, Option<String>) {
    let raw = raw.trim();
    let version = raw.split_whitespace().nth(1).map(str::to_owned);
    let inside = raw
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(inside, _)| inside);
    let mut commit = None;
    let mut date = None;
    for part in inside.into_iter().flat_map(|s| s.split(',')).map(str::trim) {
        if part.len() >= 7 && part.chars().all(|c| c.is_ascii_hexdigit()) {
            commit = Some(part.to_owned());
        } else if part.len() == 10 && part.chars().filter(|c| *c == '-').count() == 2 {
            date = Some(part.to_owned());
        }
    }
    (version, commit, date)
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
/// description: they are separated by two or more spaces.
fn split_spec(trimmed: &str) -> (&str, &str) {
    match trimmed.find("  ") {
        Some(i) => (&trimmed[..i], trimmed[i..].trim_start()),
        None => (trimmed, ""),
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
    flag.choices_hint = lines
        .iter()
        .filter_map(|l| choice_hint(l))
        .map(str::to_owned)
        .collect();
    let mut text = lines.join(" ");
    if text.ends_with(']')
        && let Some(i) = text.rfind("[default: ")
    {
        flag.default = Some(text[i + 10..text.len() - 1].trim().to_owned());
        text.truncate(i);
    }
    flag.description = text.trim().to_owned();
    caps.flags.insert(flag.name.clone(), flag);
}

/// Parses `ares --help`. Only what follows `OPTIONS:` is read: option lines
/// (indented 4 or 8 spaces, starting with `-`), their continuation lines,
/// group headings (indented exactly 4 spaces), and the closing notes at
/// column 0, which name environment variables that are not options.
pub fn parse_help(text: &str) -> Capabilities {
    let mut caps = Capabilities {
        parser_version: PARSER_VERSION,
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
                let joined = heading.join(" ");
                let label = joined.split(". ").next().unwrap_or(&joined);
                group = Some(label.trim_end_matches('.').to_owned());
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

fn store_record(dir: &Path, id: &str, help: &str, caps: &Capabilities) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    crate::util::atomic_write(&dir.join(format!("{id}.help.txt")), help.as_bytes())?;
    crate::util::atomic_write(
        &dir.join(format!("{id}.json")),
        serde_json::to_string_pretty(caps)?.as_bytes(),
    )?;
    Ok(())
}

/// The build at `binary` and what it accepts. The hash and the parsed help
/// are cached in memory and in `<state>/capabilities/`, so a binary is run
/// for `--help` once per build.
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
            let help =
                crate::ares::help_text(binary, working_dir, crate::ares::PROBE_TIMEOUT).await?;
            let mut caps = parse_help(&help);
            caps.build_id = id.clone();
            if let Err(error) = store_record(&dir, &id, &help, &caps) {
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

/// The raw help text kept for a build, if any.
pub fn stored_help(state_dir: &Path, id: &str) -> Option<String> {
    std::fs::read_to_string(
        state_dir
            .join("capabilities")
            .join(format!("{id}.help.txt")),
    )
    .ok()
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
    }

    #[test]
    fn the_help_of_192928b_parses_with_its_new_options() {
        let caps = parse_help(include_str!("../tests/fixtures/ares-help/192928b.txt"));
        assert!(caps.parse_warnings.is_empty(), "{:?}", caps.parse_warnings);
        for option in [
            "--backend",
            "--reasoning-loop-tokens",
            "--reasoning-loop-period",
            "--reasoning-loop-passages",
            "--repeat-run-tokens",
        ] {
            assert!(caps.accepts(option), "{option}");
        }
        // Everything 0a8ffef took is still there.
        let old = parse_help(HELP);
        for name in old.flags.keys() {
            assert!(caps.flags.contains_key(name), "{name} is gone");
        }
    }

    #[test]
    fn the_help_of_fc3b54d_parses_and_the_catalog_covers_it() {
        let caps = parse_help(include_str!("../tests/fixtures/ares-help/fc3b54d.txt"));
        assert!(caps.parse_warnings.is_empty(), "{:?}", caps.parse_warnings);
        for option in [
            "--cache-write-budget",
            "--max-request-context",
            "--mtp-window",
            "--ngram-table",
            "--step-profile",
        ] {
            assert!(caps.accepts(option), "{option}");
        }
        let old = parse_help(include_str!("../tests/fixtures/ares-help/192928b.txt"));
        for name in old.flags.keys() {
            assert!(caps.flags.contains_key(name), "{name} is gone");
        }
        let report = crate::options::flag_coverage(
            include_str!("../tests/fixtures/ares-help/fc3b54d.txt"),
            crate::preset::MANAGED_FLAGS,
        );
        assert_eq!(report["missing_from_catalog"], serde_json::json!([]));
        // Added in 31ab584; the catalog merged with this build hides them.
        assert_eq!(
            report["not_in_this_build"],
            serde_json::json!(["--draft-device", "--keys"])
        );
    }

    #[test]
    fn the_help_of_31ab584_parses_and_the_catalog_covers_it() {
        let caps = parse_help(include_str!("../tests/fixtures/ares-help/31ab584.txt"));
        assert!(caps.parse_warnings.is_empty(), "{:?}", caps.parse_warnings);
        for option in ["--keys", "--draft-device"] {
            assert!(caps.accepts(option), "{option}");
        }
        let old = parse_help(include_str!("../tests/fixtures/ares-help/fc3b54d.txt"));
        for name in old.flags.keys() {
            assert!(caps.flags.contains_key(name), "{name} is gone");
        }
        let report = crate::options::flag_coverage(
            include_str!("../tests/fixtures/ares-help/31ab584.txt"),
            crate::preset::MANAGED_FLAGS,
        );
        assert_eq!(report["missing_from_catalog"], serde_json::json!([]));
        assert_eq!(report["not_in_this_build"], serde_json::json!([]));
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
