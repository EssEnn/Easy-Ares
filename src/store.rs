use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::options;
use crate::util::{expand_path, now_secs, random_token, valid_id};

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config_file: PathBuf,
    pub state_dir: PathBuf,
    pub preset: PathBuf,
    pub preset_previous: PathBuf,
    pub logs_dir: PathBuf,
    pub lock_file: PathBuf,
    /// Stored Ares builds: `~/.local/share/easy-ares/builds`, or `<home>/builds`
    /// when the home folder is given.
    pub builds_dir: PathBuf,
    /// Unpacked Ares releases (their files besides the program), next to the
    /// builds.
    pub releases_dir: PathBuf,
}

impl Paths {
    pub fn discover_from(explicit_home: Option<PathBuf>) -> Result<Self> {
        let chosen = explicit_home.is_some() || std::env::var_os("EASY_ARES_HOME").is_some();
        let home = if let Some(home) = explicit_home {
            home
        } else if let Some(home) = std::env::var_os("EASY_ARES_HOME") {
            PathBuf::from(home)
        } else {
            directories::ProjectDirs::from("", "", "easy-ares")
                .map(|d| d.config_dir().to_path_buf())
                .unwrap_or_else(|| crate::util::home_dir().join(".config/easy-ares"))
        };
        std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700));
        }
        let state_dir = home.join("state");
        let logs_dir = home.join("logs");
        std::fs::create_dir_all(&state_dir)?;
        std::fs::create_dir_all(&logs_dir)?;
        let data_dir = if chosen {
            home.clone()
        } else {
            directories::ProjectDirs::from("", "", "easy-ares")
                .map(|d| d.data_dir().to_path_buf())
                .unwrap_or_else(|| home.clone())
        };
        Ok(Self {
            config_file: home.join("easy-ares.toml"),
            preset: state_dir.join("preset.ini"),
            preset_previous: state_dir.join("preset.previous.ini"),
            state_dir,
            logs_dir,
            lock_file: home.join("easy-ares.lock"),
            builds_dir: data_dir.join("builds"),
            releases_dir: data_dir.join("releases"),
            home,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FileData {
    pub version: u32,
    pub server: ServerSettings,
    pub ui: UiSettings,
    pub ares: AresSettings,
    pub models: ModelSettings,
    /// Named `tuning` until the auto-tuner was removed.
    #[serde(alias = "tuning")]
    pub tests: TestSettings,
    /// Easy-Ares' own updates (`src/update.rs`).
    pub update: UpdateSettings,
    pub configs: Vec<Config>,
    pub applied: Option<Applied>,
    pub active: Option<String>,
}

/// The Easy-Ares repository on GitHub whose releases it updates itself from.
pub const EASY_ARES_REPOSITORY: &str = "EssEnn/Easy-Ares";

/// How Easy-Ares updates itself (docs/self-update.md). `auto` has its own
/// route; the rest is only in the settings file. `PUT /settings` keeps all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    /// Look for a new release once a day, install it and restart when idle.
    pub auto: bool,
    /// `owner/name` on GitHub.
    pub repository: String,
    /// The GitHub API: tests point it at a local server.
    pub api_url: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto: false,
            repository: EASY_ARES_REPOSITORY.into(),
            api_url: GITHUB_API.into(),
        }
    }
}

/// Safety limits for test runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TestSettings {
    /// Stop a test run when a GPU reaches `max_gpu_temp`.
    pub heat_guard: bool,
    /// Degrees Celsius.
    pub max_gpu_temp: u32,
}

impl Default for TestSettings {
    fn default() -> Self {
        Self {
            heat_guard: true,
            max_gpu_temp: 85,
        }
    }
}

impl Default for FileData {
    fn default() -> Self {
        Self {
            version: 1,
            server: ServerSettings::default(),
            ui: UiSettings::default(),
            ares: AresSettings::default(),
            models: ModelSettings::default(),
            tests: TestSettings::default(),
            update: UpdateSettings::default(),
            configs: Vec::new(),
            applied: None,
            active: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSettings {
    pub listen: String,
    /// `localhost`: admin requests from loopback need no token.
    /// `token`: every admin request needs the admin token.
    pub admin_auth: String,
    pub admin_token: String,
    /// Optional key for the public OpenAI/Anthropic API.
    pub api_key: String,
    pub allow_fs_browse: bool,
    pub default_theme: String,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8080".into(),
            admin_auth: "localhost".into(),
            admin_token: random_token(),
            api_key: String::new(),
            allow_fs_browse: true,
            default_theme: "system".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// How much the dashboard shows: `auto` (the default), `basic` or
    /// `advanced`. The admin API, MCP and CLI are the same in every mode.
    pub mode: String,
    pub density: String,
    pub chart_window_seconds: u32,
    pub reduce_motion: bool,
    pub time_format: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            mode: "auto".into(),
            density: "comfortable".into(),
            chart_window_seconds: 300,
            reduce_motion: false,
            time_format: "24h".into(),
        }
    }
}

/// The dashboard modes, from the simplest.
pub const UI_MODES: &[&str] = &["auto", "basic", "advanced"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AresSettings {
    pub working_dir: String,
    pub internal_listen: String,
    pub extra_args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub log: AresLogSettings,
    pub server: AresServerSettings,
    pub startup_timeout_seconds: u64,
    pub graceful_stop_seconds: u64,
    pub auto_restart: bool,
    pub max_restarts: u32,
    pub preload_active: bool,
    pub start_on_launch: bool,
    /// Where Easy-Ares gets Ares from (`src/releases.rs`): the published
    /// releases. Easy-Ares runs only the Ares it stored itself, never one
    /// installed elsewhere. Edited through `PUT /ares/releases/settings`;
    /// `PUT /settings` keeps it. An old `[ares.source]` table is ignored.
    pub releases: AresReleaseSettings,
}

impl Default for AresSettings {
    fn default() -> Self {
        Self {
            working_dir: String::new(),
            internal_listen: "127.0.0.1:18000".into(),
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            log: AresLogSettings::default(),
            server: AresServerSettings::default(),
            startup_timeout_seconds: 30,
            graceful_stop_seconds: 60,
            auto_restart: true,
            max_restarts: 10,
            preload_active: true,
            start_on_launch: true,
            releases: AresReleaseSettings::default(),
        }
    }
}

/// The Ares repository on GitHub whose releases Easy-Ares installs.
pub const ARES_REPOSITORY: &str = "prometheion/ares";
/// GitHub's API.
pub const GITHUB_API: &str = "https://api.github.com";

/// Where Easy-Ares gets Ares releases from (docs/updates.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AresReleaseSettings {
    /// `owner/name` on GitHub.
    pub repository: String,
    /// Offer pre-releases too.
    pub prereleases: bool,
    /// The GitHub API. Only in the settings file: tests point it at a local
    /// server.
    pub api_url: String,
}

impl Default for AresReleaseSettings {
    fn default() -> Self {
        Self {
            repository: ARES_REPOSITORY.into(),
            prereleases: false,
            api_url: GITHUB_API.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AresLogSettings {
    pub level: String,
    pub format: String,
    pub file: String,
    pub text: bool,
}

impl Default for AresLogSettings {
    fn default() -> Self {
        Self {
            level: "info".into(),
            format: "json".into(),
            file: String::new(),
            text: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AresServerSettings {
    /// Total RAM for all models. Each config may set its own part.
    pub ram_limit: String,
    /// Global VRAM cap. A config may override it with an exclusive cap.
    pub vram: String,
    pub timeout: u64,
    pub allowed_hosts: String,
    pub cors_origins: String,
    /// `--backend`: `cuda`, `vulkan`, or empty for Ares to choose.
    pub backend: String,
}

impl Default for AresServerSettings {
    fn default() -> Self {
        Self {
            ram_limit: String::new(),
            vram: String::new(),
            timeout: 600,
            allowed_hosts: String::new(),
            cors_origins: String::new(),
            backend: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelSettings {
    pub directories: Vec<String>,
    pub scan_depth: usize,
    pub follow_symlinks: bool,
    pub group_split_files: bool,
}

impl Default for ModelSettings {
    fn default() -> Self {
        Self {
            directories: vec!["~/models".into(), "/models".into()],
            // Hugging Face keeps a file up to five folders deep.
            scan_depth: 5,
            follow_symlinks: false,
            group_split_files: true,
        }
    }
}

/// How long a new configuration's model stays loaded without a request.
pub const DEFAULT_IDLE_UNLOAD: &str = "10m";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub id: String,
    pub name: String,
    pub model: String,
    pub favorite: bool,
    pub aliases: Vec<String>,
    pub load_on_startup: bool,
    pub idle_unload: String,
    /// Optional server-wide VRAM cap that requires an exclusive restart.
    pub exclusive_vram: String,
    /// The Ares build this configuration runs on: a stored build id, or empty
    /// to follow the build chosen in Settings → Ares builds. Activating a
    /// configuration on another build restarts Ares on that build.
    pub ares_build: String,
    pub options: BTreeMap<String, Value>,
    /// The runtime settings Easy-Ares recommended for this configuration and
    /// why, so the editor can mark fields as recommended or changed and reset
    /// them. Metadata only: never rendered into the preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<crate::recommend::Recommended>,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            model: String::new(),
            favorite: false,
            aliases: Vec::new(),
            load_on_startup: false,
            idle_unload: DEFAULT_IDLE_UNLOAD.into(),
            exclusive_vram: String::new(),
            ares_build: String::new(),
            options: BTreeMap::new(),
            recommended: None,
            created_at: now_secs(),
            updated_at: now_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Applied {
    pub at: u64,
    pub preset_hash: String,
    pub configs: Vec<Config>,
}

#[derive(Debug, Clone)]
pub struct Store {
    pub paths: Paths,
    inner: Arc<RwLock<FileData>>,
    _lock: Arc<File>,
}

impl Store {
    /// Whether another Easy-Ares holds this data directory now.
    pub fn locked_by_other(paths: &Paths) -> bool {
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&paths.lock_file)
        else {
            return false;
        };
        let locked = file.try_lock_exclusive().is_err();
        if !locked {
            let _ = fs2::FileExt::unlock(&file);
        }
        locked
    }

    pub fn open(paths: Paths) -> Result<Self> {
        std::fs::create_dir_all(&paths.state_dir)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&paths.lock_file)
            .with_context(|| format!("opening {}", paths.lock_file.display()))?;
        lock.try_lock_exclusive()
            .context("another Easy-Ares instance is already running for this data directory")?;

        let mut without_token = false;
        let data = if paths.config_file.exists() {
            let text = std::fs::read_to_string(&paths.config_file)?;
            without_token = !names_token(&text);
            toml::from_str::<FileData>(&text)
                .with_context(|| format!("reading {}", paths.config_file.display()))?
        } else {
            let data = FileData::default();
            save_data(&paths.config_file, &data)?;
            data
        };
        // A token made here for a file without one must be the same at the
        // next start, and for `easy-ares token`.
        let data = normalize(data);
        if without_token {
            save_data(&paths.config_file, &data)?;
        }
        Ok(Self {
            paths,
            inner: Arc::new(RwLock::new(data)),
            _lock: Arc::new(lock),
        })
    }

    /// Reads the settings file without taking the instance lock, for helpers
    /// (`token`, `mcp`) that run beside a live server. Never write through it.
    pub fn read_unlocked(paths: &Paths) -> Result<FileData> {
        let text = std::fs::read_to_string(&paths.config_file)
            .with_context(|| format!("reading {}", paths.config_file.display()))?;
        toml::from_str(&text).with_context(|| format!("reading {}", paths.config_file.display()))
    }

    pub fn snapshot(&self) -> FileData {
        self.inner.read().unwrap().clone()
    }

    pub fn update<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut FileData) -> Result<T>,
    {
        let mut guard = self.inner.write().unwrap();
        let mut next = guard.clone();
        let out = f(&mut next)?;
        let next = normalize(next);
        save_data(&self.paths.config_file, &next)?;
        *guard = next;
        Ok(out)
    }

    pub fn save(&self) -> Result<()> {
        let guard = self.inner.read().unwrap();
        save_data(&self.paths.config_file, &guard)
    }

    pub fn read_applied_preset(&self) -> Option<String> {
        std::fs::read_to_string(&self.paths.preset).ok()
    }
}

/// Whether a settings file has an admin token. A file that leaves the line
/// out is read with one made up, so the parsed settings do not tell.
fn names_token(text: &str) -> bool {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|file| {
            let token = file.get("server")?.get("admin_token")?.as_str()?;
            Some(!token.trim().is_empty())
        })
        .unwrap_or(false)
}

fn normalize(mut data: FileData) -> FileData {
    if data.version == 0 {
        data.version = 1;
    }
    if data.server.admin_token.trim().is_empty() {
        data.server.admin_token = random_token();
    }
    if data.server.admin_auth != "token" {
        data.server.admin_auth = "localhost".into();
    }
    if data.server.listen.trim().is_empty() {
        data.server.listen = "127.0.0.1:8080".into();
    }
    if data.ares.releases.repository.trim().is_empty() {
        data.ares.releases.repository = ARES_REPOSITORY.into();
    }
    if data.ares.releases.api_url.trim().is_empty() {
        data.ares.releases.api_url = GITHUB_API.into();
    }
    if data.update.repository.trim().is_empty() {
        data.update.repository = EASY_ARES_REPOSITORY.into();
    }
    if data.update.api_url.trim().is_empty() {
        data.update.api_url = GITHUB_API.into();
    }
    if data.ares.internal_listen.trim().is_empty() {
        data.ares.internal_listen = "127.0.0.1:18000".into();
    }
    if data.ares.startup_timeout_seconds == 0 {
        data.ares.startup_timeout_seconds = 30;
    }
    if data.ares.graceful_stop_seconds == 0 {
        data.ares.graceful_stop_seconds = 60;
    }
    if data.models.scan_depth == 0 {
        data.models.scan_depth = ModelSettings::default().scan_depth;
    }
    if data
        .active
        .as_deref()
        .is_some_and(|id| !data.configs.iter().any(|c| c.id == id))
    {
        data.active = None;
    }
    data
}

fn save_data(path: &Path, data: &FileData) -> Result<()> {
    let text = toml::to_string_pretty(data).context("serializing configuration")?;
    // It holds the admin token and the API keys.
    crate::util::atomic_write_private(path, text.as_bytes())?;
    // A file from before keeps its mode through the rename of a new one.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn parse_listen(value: &str) -> Result<std::net::SocketAddr> {
    value
        .parse::<std::net::SocketAddr>()
        .with_context(|| format!("'{value}' is not a listen address such as 127.0.0.1:8080"))
}

impl Config {
    /// The same configuration as `other`, timestamps aside.
    pub fn same_as(&self, other: &Config) -> bool {
        let strip = |c: &Config| {
            let mut c = c.clone();
            c.created_at = 0;
            c.updated_at = 0;
            serde_json::to_value(c).unwrap_or_default()
        };
        strip(self) == strip(other)
    }

    /// The same for Ares as `other`: only what the dashboard alone shows may
    /// differ (name, favorite, the recommendation record, timestamps). Ares never sees these, so they need no apply.
    pub fn same_for_ares(&self, other: &Config) -> bool {
        let strip = |c: &Config| {
            let mut c = c.clone();
            c.name.clear();
            c.favorite = false;
            c.recommended = None;
            c.created_at = 0;
            c.updated_at = 0;
            serde_json::to_value(c).unwrap_or_default()
        };
        strip(self) == strip(other)
    }

    /// The build this configuration runs on, where `follow` is the build
    /// chosen in Settings (none before the first build is stored).
    pub fn build_on(&self, follow: Option<&str>) -> Option<String> {
        let own = self.ares_build.trim();
        if own.is_empty() {
            follow.map(str::to_owned)
        } else {
            Some(own.to_owned())
        }
    }

    pub fn validate(&self, data: &FileData, check_files: bool) -> Result<()> {
        if !valid_id(&self.id) {
            anyhow::bail!(
                "config id must be 1-80 characters of letters, digits, '-', '_' or '.' \
                 and must not begin with '.'"
            );
        }
        if self.name.trim().is_empty() {
            anyhow::bail!("config name is required");
        }
        if self.model.trim().is_empty() {
            anyhow::bail!("model file is required");
        }
        let model = expand_path(&self.model, Some(Path::new(&data.ares.working_dir)));
        if check_files && !model.is_file() {
            anyhow::bail!("model file does not exist: {}", model.display());
        }
        if let Some(other) = data
            .configs
            .iter()
            .find(|c| c.id != self.id && c.aliases.iter().any(|a| a.trim() == self.id))
        {
            anyhow::bail!(
                "config id '{}' is an alias of configuration '{}'",
                self.id,
                other.id
            );
        }
        for (index, alias) in self.aliases.iter().enumerate() {
            let alias = alias.trim();
            if self.aliases[..index].iter().any(|a| a.trim() == alias) {
                anyhow::bail!("alias '{alias}' is listed twice");
            }
            if alias.is_empty() {
                anyhow::bail!("aliases must not be empty");
            }
            if alias.contains(',') || alias.contains(char::is_whitespace) {
                anyhow::bail!("alias '{alias}' must not contain commas or spaces");
            }
            if alias == self.id {
                anyhow::bail!("alias '{alias}' is the config id");
            }
            if data.configs.iter().any(|c| {
                c.id != self.id && (c.id == alias || c.aliases.iter().any(|a| a.trim() == alias))
            }) {
                anyhow::bail!("alias '{alias}' is already used by another config");
            }
        }
        let idle = self.idle_unload.trim();
        if !idle.is_empty() && idle != "never" && crate::idle::idle_seconds(idle).is_none() {
            anyhow::bail!("idle-unload must be 'never', seconds, or a number with s, m or h");
        }
        if !self.exclusive_vram.trim().is_empty() && !options::valid_size(&self.exclusive_vram) {
            anyhow::bail!("exclusive VRAM cap must be a size such as 10G or empty");
        }
        let build = self.ares_build.trim();
        if !build.is_empty()
            && !(build.len() == 12
                && build
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        {
            anyhow::bail!(
                "ares_build must be a stored build id such as 4b5ba3c0c963, or empty to follow the build chosen in Settings"
            );
        }
        for (key, value) in &self.options {
            if key == "model"
                || matches!(
                    key.as_str(),
                    "aliases" | "load-on-startup" | "idle-unload" | "exclusive_vram"
                )
            {
                anyhow::bail!("'{key}' is a field of the configuration, not an Ares model option");
            }
            if options::find(key).is_some_and(|spec| spec.scope == options::Scope::Server) {
                anyhow::bail!(
                    "'{key}' is a server option and belongs in Settings, not a model configuration"
                );
            }
            options::validate_value(key, value)
                .map_err(|e| anyhow::anyhow!("option '{key}': {e}"))?;
        }
        if let (Some(max), Some(limit)) = (
            self.options.get("max-tokens").and_then(|v| v.as_u64()),
            self.options
                .get("max-tokens-limit")
                .and_then(|v| v.as_u64()),
        ) && max > limit
        {
            anyhow::bail!("max-tokens ({max}) is above max-tokens-limit ({limit})");
        }
        self.check_draft_device()?;
        if check_files {
            for key in ["mmproj", "draft-vocab", "ngram-table", "chat-template-file"] {
                if let Some(value) = self.options.get(key).and_then(|v| v.as_str())
                    && !value.trim().is_empty()
                {
                    let path = expand_path(value, Some(Path::new(&data.ares.working_dir)));
                    if !path.is_file() {
                        anyhow::bail!("{key} file does not exist: {}", path.display());
                    }
                }
            }
            for adapter in self.list_option("lora").unwrap_or_default() {
                let path = expand_path(&adapter, Some(Path::new(&data.ares.working_dir)));
                if !path.is_file() {
                    anyhow::bail!("lora file does not exist: {}", path.display());
                }
            }
            if let Some(drafters) = self.list_option("drafters") {
                for drafter in drafters.iter().map(String::as_str) {
                    // Kinds, not files: Ares fetches the model's own DFlash2
                    // drafter for `dflash`.
                    if options::is_drafter_kind(drafter) {
                        continue;
                    }
                    let path = expand_path(drafter, Some(Path::new(&data.ares.working_dir)));
                    if !path.is_file() {
                        anyhow::bail!("drafter file does not exist: {}", path.display());
                    }
                    // Ares takes an MTP block ("<arch>-mtp", or for qwen4exp
                    // the model's own MTP file: the block alone under the
                    // model's architecture) or a DFlash drafter from a file;
                    // a whole model is refused at load. Some published "MTP"
                    // files are labelled as the model itself (Unsloth's for
                    // Qwen3.8), so say it at save.
                    if let Ok(layout) = crate::companions::layout(&path)
                        && !crate::companions::is_drafter_file(&layout)
                    {
                        let arch = layout.architecture().unwrap_or("none");
                        anyhow::bail!(
                            "drafter file {} has the architecture '{arch}' and holds a whole model, which Ares does not take as a drafter: it needs an MTP block ('{arch}-mtp', or a qwen4exp model's own MTP file) or a DFlash drafter ('dflash')",
                            path.display()
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// The items of a list option such as `drafters` or `devices`, stored as
    /// a list or as comma-separated text; `None` when it is not set.
    fn list_option(&self, key: &str) -> Option<Vec<String>> {
        let text = match self.options.get(key)? {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Array(items) => items
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(","),
            _ => String::new(),
        };
        Some(
            text.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }

    /// What Ares refuses of `draft-device` at load and the configuration
    /// alone shows (Ares `load::qwen4exp`): it moves a DFlash drafter, so one
    /// must be named; the MTP block cannot go to a GPU of its own yet; and
    /// that GPU must be one `devices` leaves out. A drafter file's kind is
    /// Ares' to check.
    fn check_draft_device(&self) -> Result<()> {
        let Some(device) = self
            .options
            .get("draft-device")
            .and_then(|v| options::as_text(v).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let drafters = self.list_option("drafters").unwrap_or_default();
        let named_dflash = drafters
            .iter()
            .any(|d| !matches!(d.as_str(), "mtp" | "none"));
        if !named_dflash {
            anyhow::bail!(
                "draft-device moves a DFlash drafter, and drafters names none: add dflash (or a DFlash2 file) to drafters, or leave draft-device empty"
            );
        }
        if device.eq_ignore_ascii_case("head") {
            return Ok(());
        }
        if drafters.iter().any(|d| d == "mtp") {
            anyhow::bail!(
                "draft-device {device}: Ares cannot run the MTP block on a GPU of its own yet; take mtp out of drafters, or set draft-device to head"
            );
        }
        let ordinal = device.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        // Without devices the model uses every GPU.
        let Some(devices) = self.list_option("devices").filter(|d| !d.is_empty()) else {
            anyhow::bail!(
                "draft-device {device}: devices is not set, so the model uses every GPU; set devices to the GPUs the model uses, leaving {device} out, or set draft-device to head"
            );
        };
        let uses = devices
            .iter()
            .any(|d| d.trim_start_matches(|c: char| c.is_ascii_alphabetic()) == ordinal);
        if uses {
            anyhow::bail!(
                "draft-device {device} is a GPU the model uses (devices); name one that devices leaves out, or head"
            );
        }
        if self.splits_by_layers(&devices) {
            anyhow::bail!(
                "draft-device {device}: Ares keeps the drafter of a model split by layers beside the model's output head; set draft-device to head, or choose another split"
            );
        }
        Ok(())
    }

    /// Whether the options alone say that Ares splits a mixture by layers
    /// (Ares `load::qwen4exp::split_by_layers`): `split` says so, or is empty
    /// and the GPUs share no layer, as several on Vulkan or more than two on
    /// CUDA. Two GPUs named by number alone may be either.
    fn splits_by_layers(&self, devices: &[String]) -> bool {
        let split = self
            .options
            .get("split")
            .and_then(|v| options::as_text(v).ok())
            .unwrap_or_default();
        match split.trim() {
            "" => {
                let vulkan = |d: &String| d.to_ascii_lowercase().starts_with("vulkan");
                devices.len() > 2 || (devices.len() == 2 && devices.iter().any(vulkan))
            }
            split => split == "layer",
        }
    }
}

impl FileData {
    pub fn config(&self, id: &str) -> Option<&Config> {
        self.configs.iter().find(|c| c.id == id)
    }

    pub fn favorite_configs(&self) -> impl Iterator<Item = &Config> {
        self.configs.iter().filter(|c| c.favorite)
    }

    pub fn applied_contains(&self, id: &str) -> bool {
        self.applied
            .as_ref()
            .is_some_and(|a| a.configs.iter().any(|c| c.id == id))
    }

    /// The time to save `config` with. Pending compares save times, so a save
    /// that is the same for Ares as what was applied (a rename, an undo, an
    /// edit typed back) takes the applied copy's time; any other save takes
    /// the time now, or a later one: times are whole seconds, and an edit in the
    /// second of the applied save is still an edit.
    pub fn saved_at(&self, config: &Config) -> u64 {
        let applied = self
            .applied
            .as_ref()
            .and_then(|a| a.configs.iter().find(|c| c.id == config.id));
        match applied {
            Some(applied) if applied.same_for_ares(config) => applied.updated_at,
            Some(applied) => now_secs().max(applied.updated_at + 1),
            None => now_secs(),
        }
    }

    pub fn pending(&self) -> bool {
        match &self.applied {
            None => !self.configs.is_empty(),
            Some(applied) => {
                self.configs.iter().any(|c| {
                    !applied
                        .configs
                        .iter()
                        .any(|a| a.id == c.id && a.updated_at == c.updated_at)
                }) || applied
                    .configs
                    .iter()
                    .any(|a| !self.configs.iter().any(|c| c.id == a.id))
            }
        }
    }

    /// The configurations Ares was last given: the applied ones, or the saved
    /// ones before the first apply.
    pub fn applied_configs(&self) -> &[Config] {
        match &self.applied {
            Some(applied) => &applied.configs,
            None => &self.configs,
        }
    }

    /// What Ares runs for `configs`: the build, and these settings with only
    /// the configurations on that build. `follow` is the build chosen in
    /// Settings.
    pub fn for_build(
        &self,
        configs: &[Config],
        follow: Option<&str>,
    ) -> (Option<String>, FileData) {
        let build = running_build(configs, self.active.as_deref(), follow);
        let mut view = self.clone();
        view.configs = configs
            .iter()
            .filter(|c| c.build_on(follow) == build)
            .cloned()
            .collect();
        (build, view)
    }
}

/// The build Ares runs: the active configuration's. With none active, the
/// build chosen in Settings when a configuration follows it, else the build
/// of the first configuration.
pub fn running_build(
    configs: &[Config],
    active: Option<&str>,
    follow: Option<&str>,
) -> Option<String> {
    if let Some(config) = active.and_then(|id| configs.iter().find(|c| c.id == id)) {
        return config.build_on(follow);
    }
    if configs.is_empty()
        || configs
            .iter()
            .any(|c| c.build_on(follow).as_deref() == follow)
    {
        return follow.map(str::to_owned);
    }
    configs
        .iter()
        .min_by(|a, b| a.id.cmp(&b.id))?
        .build_on(follow)
}

#[cfg(test)]
mod build_tests {
    use super::*;

    fn config(id: &str, build: &str) -> Config {
        Config {
            id: id.into(),
            ares_build: build.into(),
            ..Config::default()
        }
    }

    #[test]
    fn ares_runs_the_active_configurations_build_with_the_configurations_on_it() {
        let mut data = FileData {
            configs: vec![
                config("a", ""),
                config("b", "0a8ffef00000"),
                config("c", "192928b00000"),
            ],
            ..FileData::default()
        };
        let follow = Some("192928b00000");
        let configs = data.configs.clone();
        // Nothing active: the Settings build, with what follows it and what
        // is pinned to it.
        let (build, view) = data.for_build(&configs, follow);
        assert_eq!(build.as_deref(), follow);
        let ids: Vec<_> = view.configs.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        // A pinned configuration active: its build, alone.
        data.active = Some("b".into());
        let (build, view) = data.for_build(&configs, follow);
        assert_eq!(build.as_deref(), Some("0a8ffef00000"));
        assert_eq!(view.configs.len(), 1);
        assert_eq!(view.configs[0].id, "b");
        // Before any build is stored nothing names a build.
        data.active = None;
        let (build, view) = data.for_build(&[config("a", "")], None);
        assert_eq!(build, None);
        assert_eq!(view.configs.len(), 1);
    }

    #[test]
    fn a_build_id_is_twelve_hex_digits() {
        let data = FileData::default();
        let mut c = config("a", "0A8FFEF");
        c.name = "A".into();
        c.model = "/nonexistent.gguf".into();
        assert!(
            c.validate(&data, false)
                .unwrap_err()
                .to_string()
                .contains("ares_build")
        );
        c.ares_build = "4b5ba3c0c963".into();
        assert!(c.validate(&data, false).is_ok());
    }

    #[test]
    fn a_draft_device_is_refused_where_ares_would_refuse_the_load() {
        let data = FileData::default();
        let check = |options: serde_json::Value| {
            let mut c = config("a", "");
            c.name = "A".into();
            c.model = "/nonexistent.gguf".into();
            c.options = serde_json::from_value(options).unwrap();
            c.validate(&data, false).map_err(|e| e.to_string())
        };
        use serde_json::json;
        // It moves a DFlash drafter, so one must be named.
        let none = check(json!({ "draft-device": "1" })).unwrap_err();
        assert!(none.contains("drafters names none"), "{none}");
        let mtp_only = check(json!({ "draft-device": "head", "drafters": ["mtp"] })).unwrap_err();
        assert!(mtp_only.contains("drafters names none"), "{mtp_only}");
        assert!(
            check(json!({ "draft-device": "1", "drafters": ["dflash"], "devices": ["0"] })).is_ok()
        );
        assert!(
            check(json!({ "draft-device": "CUDA1", "drafters": "/m/dflash.gguf", "devices": "0" }))
                .is_ok()
        );
        // Without devices the model uses every GPU, that one too.
        let all = check(json!({ "draft-device": "1", "drafters": ["dflash"] })).unwrap_err();
        assert!(all.contains("devices is not set"), "{all}");
        assert!(check(json!({ "draft-device": "head", "drafters": ["dflash"] })).is_ok());
        // The MTP block cannot go to a GPU of its own yet; beside the head it can.
        let mtp = check(json!({ "draft-device": "1", "drafters": ["mtp", "dflash"] })).unwrap_err();
        assert!(mtp.contains("MTP block"), "{mtp}");
        assert!(check(json!({ "draft-device": "head", "drafters": ["mtp", "dflash"] })).is_ok());
        // Not a GPU the model uses, by number or by name.
        let used = check(
            json!({ "draft-device": "CUDA1", "drafters": ["dflash"], "devices": ["0", "1"] }),
        )
        .unwrap_err();
        assert!(used.contains("a GPU the model uses"), "{used}");
        let used = check(json!({ "draft-device": "1", "drafters": "dflash", "devices": "0,1" }))
            .unwrap_err();
        assert!(used.contains("a GPU the model uses"), "{used}");
        assert!(
            check(json!({ "draft-device": "2", "drafters": ["dflash"], "devices": ["0", "1"] }))
                .is_ok()
        );
        // A value Ares cannot read is refused before any of that.
        // A mixture split by layers keeps its drafter beside the output head.
        for (devices, split, by_layers) in [
            ("0,1", "layer", true),
            ("0,1", "tensor", false),
            ("0,1", "", false),
            ("0,1,2", "", true),
            ("0,1,2", "tensor", false),
            ("Vulkan0,Vulkan1", "", true),
        ] {
            let options = |device: &str| json!({ "draft-device": device, "drafters": "dflash", "devices": devices, "split": split });
            let own = check(options("3"));
            assert_eq!(own.is_err(), by_layers, "{devices} {split}: {own:?}");
            if let Err(error) = own {
                assert!(error.contains("split by layers"), "{error}");
            }
            assert!(check(options("head")).is_ok(), "{devices} {split}");
        }
        let bad = check(json!({ "draft-device": "gpu1", "drafters": ["dflash"] })).unwrap_err();
        assert!(bad.contains("draft-device"), "{bad}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dashboard_mode_defaults_to_auto_and_round_trips() {
        // A settings file from before the modes has no `mode`: it opens in Auto.
        let old: FileData = toml::from_str("[ui]\ndensity = \"compact\"\n").unwrap();
        assert_eq!(old.ui.mode, "auto");
        assert_eq!(old.ui.density, "compact");
        let mut data = FileData::default();
        data.ui.mode = "advanced".into();
        let text = toml::to_string(&data).unwrap();
        let back: FileData = toml::from_str(&text).unwrap();
        assert_eq!(back.ui.mode, "advanced");
        assert!(UI_MODES.contains(&"basic"));
    }

    #[test]
    fn settings_from_before_the_auto_tuner_went_still_load() {
        let old: FileData = toml::from_str(
            "[tuning]\nheat_guard = false\nmax_gpu_temp = 80\n\n\
             [[configs]]\nid = \"a-tuned\"\nname = \"A\"\nmodel = \"/m/a.gguf\"\n\
             [configs.tuned]\njob = \"tune-1\"\ncandidate = 3\nbase_config_id = \"a\"\n\
             objective = \"balanced\"\nat = 1795992855\n\
             [configs.tuned.changed]\ncontext = 100352\n",
        )
        .unwrap();
        assert!(!old.tests.heat_guard);
        assert_eq!(old.tests.max_gpu_temp, 80);
        assert_eq!(old.configs[0].id, "a-tuned");
        let text = toml::to_string(&old).unwrap();
        assert!(text.contains("[tests]") && !text.contains("[tuning]"));
    }

    fn temp_paths() -> Paths {
        let dir = std::env::temp_dir().join(format!("easy-ares-test-{}", random_token()));
        std::fs::create_dir_all(&dir).unwrap();
        Paths {
            home: dir.clone(),
            config_file: dir.join("easy-ares.toml"),
            state_dir: dir.join("state"),
            preset: dir.join("state/preset.ini"),
            preset_previous: dir.join("state/preset.previous.ini"),
            logs_dir: dir.join("logs"),
            lock_file: dir.join("easy-ares.lock"),
            builds_dir: dir.join("builds"),
            releases_dir: dir.join("releases"),
        }
    }

    #[test]
    fn a_token_made_for_a_file_without_one_is_saved() {
        // Left empty, left out, and no `[server]` at all.
        for text in [
            "[server]\nlisten = \"127.0.0.1:8080\"\nadmin_token = \"\"\n",
            "[server]\nlisten = \"127.0.0.1:8080\"\n",
            "[ui]\ndensity = \"compact\"\n",
        ] {
            let paths = temp_paths();
            std::fs::write(&paths.config_file, text).unwrap();
            let store = Store::open(paths.clone()).unwrap();
            let made = store.snapshot().server.admin_token;
            assert!(!made.is_empty());
            // Read twice: a token that is not in the file differs each time.
            for _ in 0..2 {
                let saved = Store::read_unlocked(&paths).unwrap().server.admin_token;
                assert_eq!(saved, made, "{text}");
            }
            let _ = std::fs::remove_dir_all(paths.home);
        }
    }

    #[test]
    fn names_that_would_clash_and_idle_times_nothing_reads_are_refused() {
        let named = |id: &str, aliases: &[&str]| Config {
            id: id.into(),
            name: id.into(),
            model: "/nonexistent.gguf".into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            ..Config::default()
        };
        let data = FileData {
            configs: vec![named("a", &["default"])],
            ..FileData::default()
        };
        let refused = |c: &Config| c.validate(&data, false).unwrap_err().to_string();
        // An id another configuration answers to as an alias.
        assert!(refused(&named("default", &[])).contains("alias of configuration 'a'"));
        assert!(refused(&named("b", &["x", "x"])).contains("listed twice"));
        assert!(named("b", &["x", "y"]).validate(&data, false).is_ok());
        // Each was taken, and then read as "never".
        for idle in [
            "10mm",
            "5hms",
            "99999999999999999999h",
            "9999999999999999999h",
        ] {
            let mut c = named("b", &[]);
            c.idle_unload = idle.into();
            assert!(refused(&c).contains("idle-unload"), "{idle}");
        }
    }

    #[test]
    fn store_round_trips() {
        let paths = temp_paths();
        std::fs::create_dir_all(&paths.state_dir).unwrap();
        let store = Store::open(paths.clone()).unwrap();
        let file = std::env::temp_dir().join("dummy.gguf");
        std::fs::write(&file, b"GGUF").unwrap();
        store
            .update(|data| {
                data.configs.push(Config {
                    id: "test".into(),
                    name: "Test".into(),
                    model: file.to_string_lossy().into_owned(),
                    favorite: true,
                    created_at: 1,
                    updated_at: 1,
                    ..Config::default()
                });
                Ok(())
            })
            .unwrap();
        drop(store);
        let reopened = Store::open(paths).unwrap();
        assert_eq!(reopened.snapshot().configs.len(), 1);
        assert!(reopened.snapshot().configs[0].favorite);
    }

    #[test]
    fn an_edit_in_the_second_of_the_applied_save_is_pending() {
        let mut config = Config {
            id: "test".into(),
            updated_at: now_secs() + 1,
            ..Config::default()
        };
        let mut data = FileData {
            applied: Some(Applied {
                at: 0,
                preset_hash: String::new(),
                configs: vec![config.clone()],
            }),
            ..FileData::default()
        };
        config.options.insert("context".into(), 4096.into());
        config.updated_at = data.saved_at(&config);
        data.configs = vec![config];
        assert!(data.pending());
    }

    #[test]
    fn a_save_back_to_the_applied_version_is_not_pending() {
        let applied = Config {
            id: "test".into(),
            options: BTreeMap::from([("context".into(), 8192.into())]),
            created_at: 1,
            updated_at: 5,
            ..Config::default()
        };
        let mut data = FileData {
            configs: vec![applied.clone()],
            applied: Some(Applied {
                at: 5,
                preset_hash: String::new(),
                configs: vec![applied.clone()],
            }),
            ..FileData::default()
        };
        assert!(!data.pending());

        // The same settings saved again keep the applied time.
        let mut same = applied.clone();
        same.updated_at = 99;
        assert_eq!(data.saved_at(&same), 5);

        // So does a change Ares never sees: name, favorite.
        let mut renamed = applied.clone();
        renamed.name = "Renamed".into();
        renamed.favorite = true;
        assert_eq!(data.saved_at(&renamed), 5);
        assert!(!renamed.same_as(&applied), "history still keeps the rename");

        // Any change Ares sees takes the time now and is pending.
        let mut edited = applied.clone();
        edited.options.insert("context".into(), 4096.into());
        let at = data.saved_at(&edited);
        assert!(at > 5);
        edited.updated_at = at;
        data.configs = vec![edited];
        assert!(data.pending());

        // A configuration that was never applied takes the time now.
        let mut other = applied;
        other.id = "other".into();
        assert!(data.saved_at(&other) > 5);
    }
}

#[cfg(test)]
mod drafter_tests {
    use super::*;

    /// A GGUF header with only `general.architecture`.
    fn gguf_with_arch(path: &Path, arch: &str) {
        gguf(path, arch, &[], &[]);
    }

    /// A GGUF header: `general.architecture`, integer keys under the
    /// architecture's name, and tensors of the given dimensions.
    fn gguf(path: &Path, arch: &str, keys: &[(&str, u32)], tensors: &[(&str, &[u64])]) {
        let text = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        let mut b = Vec::new();
        b.extend_from_slice(b"GGUF");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
        b.extend_from_slice(&(1 + keys.len() as u64).to_le_bytes());
        text(&mut b, "general.architecture");
        b.extend_from_slice(&8u32.to_le_bytes());
        text(&mut b, arch);
        for (key, value) in keys {
            text(&mut b, &format!("{arch}.{key}"));
            b.extend_from_slice(&4u32.to_le_bytes());
            b.extend_from_slice(&value.to_le_bytes());
        }
        for (name, dims) in tensors {
            text(&mut b, name);
            b.extend_from_slice(&(dims.len() as u32).to_le_bytes());
            for d in *dims {
                b.extend_from_slice(&d.to_le_bytes());
            }
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u64.to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn a_drafter_file_labelled_as_a_whole_model_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("model.gguf");
        gguf_with_arch(&model, "qwen4exp");
        let good = dir.path().join("mtp-q2_0.gguf");
        gguf_with_arch(&good, "qwen4exp-mtp");
        // Unsloth's "MTP" files for Qwen3.8 carry the model's architecture.
        let bad = dir.path().join("mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf");
        gguf_with_arch(&bad, "qwen4exp");
        // The model's own MTP file (Unsloth's for Qwen4-35B-A3B since 7 Dec):
        // the block alone, as layer 40 of a 41-block file of the model's
        // architecture. Ares takes it.
        let own = dir.path().join("mtp-Qwen4-35B-A3B-Q8_0.gguf");
        gguf(
            &own,
            "qwen4exp",
            &[("block_count", 41), ("nextn_predict_layers", 1)],
            &[("blk.40.nextn.eh_proj.weight", &[4096, 2048])],
        );
        let data = FileData::default();
        let config = |drafter: &Path| {
            let mut c = Config {
                id: "fn".into(),
                name: "fn".into(),
                model: model.to_string_lossy().into_owned(),
                ..Config::default()
            };
            c.options.insert(
                "drafters".into(),
                serde_json::json!([drafter.to_string_lossy()]),
            );
            c
        };
        assert!(config(&good).validate(&data, true).is_ok());
        assert!(config(&own).validate(&data, true).is_ok());
        let error = config(&bad).validate(&data, true).unwrap_err().to_string();
        assert!(
            error.contains("'qwen4exp'") && error.contains("'qwen4exp-mtp'"),
            "{error}"
        );
        let mut builtin = config(&good);
        builtin
            .options
            .insert("drafters".into(), serde_json::json!(["mtp"]));
        assert!(builtin.validate(&data, true).is_ok());
        // dflash is a kind too: Ares fetches the model's DFlash2 drafter.
        builtin
            .options
            .insert("drafters".into(), serde_json::json!(["dflash"]));
        assert!(builtin.validate(&data, true).is_ok());
    }
}
