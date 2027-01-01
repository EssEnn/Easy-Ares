//! Ares from its published releases (docs/updates.md): the only way
//! Easy-Ares gets Ares. A check lists the releases on GitHub; a download
//! takes the asset made for this machine, checks its SHA-256, unpacks it and
//! stores the program in the build store (`src/builds.rs`) like any other
//! build. The first one stored becomes the one Ares runs; later ones wait
//! until the user switches. Nothing is checked or downloaded unless the user
//! asks.
//!
//! An unpacked release stays in `<data>/releases/<tag>/` without its program
//! (the build store keeps that), for the files beside it: the draft
//! vocabularies of `docs/user/draft-vocab`, taken from the source at the
//! release's tag when the archive does not carry them.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::events::EventBus;
use crate::store::AresReleaseSettings;
use crate::util::{atomic_write, now_secs};

/// Lines of a job's log kept for the dashboard.
const LOG_LINES: usize = 200;
/// Releases listed after a check.
const RELEASES_SHOWN: usize = 20;
/// The largest asset Easy-Ares downloads.
const MAX_ASSET_BYTES: u64 = 8 << 30;
/// Ares' ready draft vocabularies, in its repository and in an unpacked
/// release.
pub const DRAFT_VOCAB: &str = "docs/user/draft-vocab";
/// The most vocabulary files taken, and the largest one (Ares' are under
/// 400 kB).
const MAX_VOCAB_FILES: usize = 64;
const MAX_VOCAB_BYTES: u64 = 8 << 20;

/// One file of a release.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// GitHub's checksum of the file, `sha256:<hex>`, when it gives one.
    pub digest: Option<String>,
}

/// A published release.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Release {
    pub tag: String,
    pub name: String,
    /// ISO 8601, as GitHub gives it: newer releases sort after older ones.
    pub published_at: String,
    pub prerelease: bool,
    pub url: String,
    pub assets: Vec<Asset>,
}

/// A release stored in the build store.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Installed {
    pub tag: String,
    pub build_id: String,
    pub published_at: String,
    pub at: u64,
}

/// What the last check found, and the releases stored; kept across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub checked_at: Option<u64>,
    pub repository: String,
    /// Newest first, pre-releases only when the settings offer them.
    pub releases: Vec<Release>,
    pub installed: Vec<Installed>,
}

impl Saved {
    /// The newest release stored here.
    pub fn newest_installed(&self) -> Option<&Installed> {
        self.installed
            .iter()
            .max_by(|a, b| a.published_at.cmp(&b.published_at))
    }

    /// Forgets the releases whose build is no longer in the build store
    /// (pruned or deleted): they are not installed any more, so they are
    /// offered again.
    pub fn keep_stored(&mut self, stored: impl Fn(&str) -> bool) {
        self.installed.retain(|i| stored(&i.build_id));
    }

    /// Tags of the releases found that are newer than any stored here: all of
    /// them when none is stored.
    pub fn newer(&self) -> Vec<String> {
        let newest = self.newest_installed().map(|i| i.published_at.as_str());
        self.releases
            .iter()
            .filter(|r| newest.is_none_or(|n| r.published_at.as_str() > n))
            .map(|r| r.tag.clone())
            .collect()
    }
}

/// How far a download has come.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Progress {
    /// `download`, `unpack` or `store`.
    pub phase: String,
    /// Bytes downloaded.
    pub done: u64,
    /// The asset's size.
    pub total: u64,
}

/// A check or a download under way, or the last one.
#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    /// `check` or `download`.
    pub kind: String,
    /// running, done, failed or cancelled.
    pub status: String,
    pub step: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    pub release: Option<String>,
    pub asset: Option<String>,
    /// The stored build a finished download gave.
    pub build_id: Option<String>,
    /// Whether that build became the one Ares runs (only when none was).
    pub activated: bool,
    pub progress: Option<Progress>,
    pub log: VecDeque<String>,
}

struct Inner {
    saved: Saved,
    job: Option<Job>,
    cancel: Option<watch::Sender<bool>>,
}

pub struct Releases {
    /// `<data>/releases`: unpacked releases and the download folder.
    dir: PathBuf,
    state_file: PathBuf,
    inner: Mutex<Inner>,
    events: EventBus,
}

/// What this machine runs, for picking a release's asset.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub os: String,
    pub arch: String,
    /// `cuda`, `hip` or `vulkan`: the GPU backend asked for in Settings, else CUDA
    /// when an NVIDIA GPU answers, else Vulkan.
    pub backend: String,
}

impl Machine {
    pub fn this(backend_setting: &str, nvidia: bool) -> Self {
        let backend = match backend_setting.trim() {
            "" if nvidia => "cuda",
            "" => "vulkan",
            other => other,
        };
        Self {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            backend: backend.into(),
        }
    }
}

impl Releases {
    pub fn open(dir: PathBuf, state_dir: &Path, events: EventBus) -> Self {
        let state_file = state_dir.join("releases.json");
        let saved = std::fs::read_to_string(&state_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            dir,
            state_file,
            inner: Mutex::new(Inner {
                saved,
                job: None,
                cancel: None,
            }),
            events,
        }
    }

    pub fn saved(&self) -> Saved {
        self.inner.lock().unwrap().saved.clone()
    }

    pub fn job(&self) -> Option<Job> {
        self.inner.lock().unwrap().job.clone()
    }

    pub fn running(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .job
            .as_ref()
            .is_some_and(|j| j.status == "running")
    }

    /// Asks the running job to stop. False when none runs.
    pub fn cancel(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        match (&inner.job, &inner.cancel) {
            (Some(job), Some(cancel)) if job.status == "running" => {
                let _ = cancel.send(true);
                true
            }
            _ => false,
        }
    }

    /// Stops a running download and waits a little for it to end.
    pub async fn shutdown(&self) {
        if !self.cancel() {
            return;
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.running() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    fn begin(&self, kind: &str) -> Result<(String, watch::Receiver<bool>)> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(job) = &inner.job
            && job.status == "running"
        {
            anyhow::bail!(
                "an Ares release {} is already running; wait for it or cancel it",
                job.kind
            );
        }
        let id = crate::util::operation_id();
        let (tx, rx) = watch::channel(false);
        inner.cancel = Some(tx);
        inner.job = Some(Job {
            id: id.clone(),
            kind: kind.into(),
            status: "running".into(),
            step: "starting".into(),
            started_at: now_secs(),
            ended_at: None,
            error: None,
            release: None,
            asset: None,
            build_id: None,
            activated: false,
            progress: None,
            log: VecDeque::new(),
        });
        drop(inner);
        self.announce();
        Ok((id, rx))
    }

    fn announce(&self) {
        let job = self.job();
        self.events.send(
            "releases",
            serde_json::json!({
                "kind": job.as_ref().map(|j| j.kind.clone()),
                "status": job.as_ref().map(|j| j.status.clone()),
                "step": job.as_ref().map(|j| j.step.clone()),
            }),
        );
    }

    fn with_job(&self, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.inner.lock().unwrap().job.as_mut() {
            f(job);
        }
    }

    fn step(&self, step: &str) {
        self.with_job(|job| {
            job.step = step.into();
            push_line(&mut job.log, format!("== {step}"));
        });
        self.announce();
    }

    fn line(&self, line: String) {
        self.with_job(|job| push_line(&mut job.log, line));
    }

    fn phase(&self, phase: &str, total: u64) {
        self.with_job(|job| {
            job.progress = Some(Progress {
                phase: phase.into(),
                done: 0,
                total,
            });
        });
    }

    fn finish(&self, result: &Result<()>, cancelled: bool) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.cancel = None;
            if let Some(job) = inner.job.as_mut() {
                job.ended_at = Some(now_secs());
                match result {
                    Ok(()) => {
                        job.status = "done".into();
                        job.step = "done".into();
                    }
                    Err(_) if cancelled => {
                        job.status = "cancelled".into();
                        job.step = "cancelled".into();
                    }
                    Err(error) => {
                        job.status = "failed".into();
                        job.error = Some(format!("{error:#}"));
                        push_line(&mut job.log, format!("error: {error:#}"));
                    }
                }
            }
        }
        self.announce();
    }

    fn save(&self) -> Result<()> {
        let saved = self.saved();
        atomic_write(
            &self.state_file,
            serde_json::to_string_pretty(&saved)?.as_bytes(),
        )
        .with_context(|| format!("writing {}", self.state_file.display()))
    }

    /// Lists the releases of the repository.
    pub fn start_check(self: &Arc<Self>, settings: AresReleaseSettings) -> Result<String> {
        validate_settings(&settings)?;
        let (id, cancel) = self.begin("check")?;
        let this = self.clone();
        tokio::spawn(async move {
            let result = this.check(&settings, cancel.clone()).await.map(|_| ());
            this.finish(&result, *cancel.borrow());
        });
        Ok(id)
    }

    async fn check(
        &self,
        settings: &AresReleaseSettings,
        cancel: watch::Receiver<bool>,
    ) -> Result<Vec<Release>> {
        self.step(&format!("listing the releases of {}", settings.repository));
        let releases = until_cancelled(cancel, fetch_releases(settings)).await??;
        self.line(format!("{} releases found", releases.len()));
        {
            let mut inner = self.inner.lock().unwrap();
            inner.saved.checked_at = Some(now_secs());
            inner.saved.repository = settings.repository.clone();
            inner.saved.releases = releases.clone();
        }
        self.save()?;
        Ok(releases)
    }

    /// Downloads a release (`tag`, or the newest), checks it and stores its
    /// program in the build store.
    pub fn start_download(
        self: &Arc<Self>,
        state: crate::state::AppState,
        tag: Option<String>,
    ) -> Result<String> {
        if let Some(tag) = &tag {
            validate_tag(tag)?;
        }
        let settings = state.store.snapshot().ares.releases;
        validate_settings(&settings)?;
        let (id, cancel) = self.begin("download")?;
        let this = self.clone();
        tokio::spawn(async move {
            let result = this.download(&state, &settings, tag, cancel.clone()).await;
            this.finish(&result, *cancel.borrow());
            if result.is_ok() {
                state
                    .events
                    .send("builds", serde_json::json!({ "built": true }));
            }
        });
        Ok(id)
    }

    async fn download(
        &self,
        state: &crate::state::AppState,
        settings: &AresReleaseSettings,
        tag: Option<String>,
        cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        let releases = self.check(settings, cancel.clone()).await?;
        let release = match &tag {
            Some(tag) => releases
                .iter()
                .find(|r| &r.tag == tag)
                .with_context(|| format!("{} has no release {tag}", settings.repository))?,
            None => releases
                .first()
                .with_context(|| format!("{} has published no release yet, and Easy-Ares installs only published ones. Try again later, or name another repository under Settings, Ares", settings.repository))?,
        };
        let data = state.store.snapshot();
        let hardware = crate::admin::read_hardware(state).await;
        let machine = Machine::this(&data.ares.server.backend, !hardware.gpus.is_empty());
        let asset = pick_asset(release, &machine)?.clone();
        self.with_job(|job| {
            job.release = Some(release.tag.clone());
            job.asset = Some(asset.name.clone());
        });
        let client = http_client()?;
        let expected =
            until_cancelled(cancel.clone(), expected_sha256(&client, release, &asset)).await??;

        // Only one job runs at a time: whatever is in the download folder was
        // left by a download that failed, was stopped, or died with
        // Easy-Ares.
        let staging = self.dir.join("download");
        if staging.exists() {
            std::fs::remove_dir_all(&staging)
                .with_context(|| format!("emptying {}", staging.display()))?;
        }
        std::fs::create_dir_all(&staging)
            .with_context(|| format!("creating {}", staging.display()))?;
        let file = staging.join(&asset.name);
        self.step(&format!("downloading {} ({})", asset.name, release.tag));
        self.phase("download", asset.size);
        let fetched = until_cancelled(
            cancel.clone(),
            fetch_to(&client, &asset, &file, |done| {
                self.with_job(|job| {
                    if let Some(p) = job.progress.as_mut() {
                        p.done = done;
                    }
                })
            }),
        )
        .await
        .and_then(|r| r);
        let got = match fetched {
            Ok(got) => got,
            Err(error) => {
                // A partial file is of no use, and may be gigabytes.
                let _ = std::fs::remove_file(&file);
                return Err(error);
            }
        };
        if !got.eq_ignore_ascii_case(&expected) {
            let _ = std::fs::remove_file(&file);
            anyhow::bail!(
                "{} is not the file the release lists: SHA-256 {got}, expected {expected}; nothing was stored",
                asset.name
            );
        }
        self.line(format!("SHA-256 {got} checked"));

        self.step("unpacking");
        self.phase("unpack", 1);
        let folder = self.dir.join(safe_name(&release.tag));
        let unpacked = {
            let (file, folder) = (file.clone(), folder.clone());
            tokio::task::spawn_blocking(move || unpack(&file, &folder)).await
        };
        // Unpacked or not, the archive is done with.
        let _ = std::fs::remove_file(&file);
        let program = unpacked.context("unpacking")??;
        // Ares' archive holds the program and its licences only; the draft
        // vocabularies are in its source. Ares runs without them, so a
        // failure here is told and does not stop the installation.
        if !has_draft_vocab(&folder) {
            self.step("fetching the draft vocabularies");
            let fetched = until_cancelled(
                cancel.clone(),
                fetch_draft_vocab(&client, settings, &release.tag, &folder),
            )
            .await?;
            self.line(match fetched {
                Ok(count) => format!("{count} draft vocabularies stored"),
                Err(error) => format!("installed without draft vocabularies: {error:#}"),
            });
        }

        self.step("storing the program");
        self.phase("store", 1);
        // Looked at before this one is stored: with nothing to run yet, the
        // new build becomes the one Ares runs.
        let none_active = state.builds.current_binary().is_none();
        let record = state
            .builds
            .import(
                &program.to_string_lossy(),
                &data.ares.working_dir,
                &state.store.paths.state_dir,
            )
            .await
            .context("storing the Ares release")?;
        // The build store keeps the program; the rest of the release stays.
        let _ = std::fs::remove_file(&program);
        if record.label.is_empty() {
            let _ = state
                .builds
                .set_label(&record.id, &format!("release {}", release.tag));
        }
        if none_active {
            state.builds.set_active(&record.id)?;
        }
        let saved = crate::builds::saved(&state.store.snapshot().configs);
        state.builds.prune(&saved);
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(job) = inner.job.as_mut() {
                job.build_id = Some(record.id.clone());
                job.activated = none_active;
                push_line(&mut job.log, format!("stored as {}", record.name()));
            }
            inner.saved.installed.retain(|i| i.tag != release.tag);
            // The prune above may have removed an earlier release's build.
            inner.saved.keep_stored(|id| state.builds.get(id).is_some());
            inner.saved.installed.push(Installed {
                tag: release.tag.clone(),
                build_id: record.id.clone(),
                published_at: release.published_at.clone(),
                at: now_secs(),
            });
        }
        self.save()
    }
}

/// Streams the asset into `file`, telling `progress` the bytes so far;
/// returns its SHA-256.
pub(crate) async fn fetch_to(
    client: &reqwest::Client,
    asset: &Asset,
    file: &Path,
    progress: impl Fn(u64),
) -> Result<String> {
    let mut response = client
        .get(&asset.url)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .with_context(|| format!("downloading {}", asset.name))?
        .error_for_status()
        .with_context(|| format!("downloading {}", asset.name))?;
    let mut out =
        std::fs::File::create(file).with_context(|| format!("creating {}", file.display()))?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("downloading {}", asset.name))?
    {
        done += chunk.len() as u64;
        if done > MAX_ASSET_BYTES {
            anyhow::bail!(
                "{} is larger than {} GiB",
                asset.name,
                MAX_ASSET_BYTES >> 30
            );
        }
        hasher.update(&chunk);
        out.write_all(&chunk)
            .with_context(|| format!("writing {}", file.display()))?;
        progress(done);
    }
    out.sync_all().ok();
    Ok(hex(&hasher.finalize()))
}

/// Whether the unpacked release brought draft vocabularies, wherever its
/// archive has its top folder.
fn has_draft_vocab(folder: &Path) -> bool {
    walkdir::WalkDir::new(folder)
        .max_depth(5)
        .into_iter()
        .filter_map(|e| e.ok())
        .any(|e| e.file_type().is_dir() && e.path().ends_with(DRAFT_VOCAB))
}

/// Takes the draft vocabularies of the source at `tag` into
/// `<folder>/docs/user/draft-vocab`; returns how many. All of them or none:
/// the folder appears once every file is there.
async fn fetch_draft_vocab(
    client: &reqwest::Client,
    settings: &AresReleaseSettings,
    tag: &str,
    folder: &Path,
) -> Result<usize> {
    let mut url = reqwest::Url::parse(&format!(
        "{}/repos/{}/contents/{DRAFT_VOCAB}",
        settings.api_url.trim_end_matches('/'),
        settings.repository
    ))?;
    url.query_pairs_mut().append_pair("ref", tag);
    let body: Value = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("listing the draft vocabularies")?
        .json()
        .await
        .context("reading the list of draft vocabularies")?;
    let files = vocab_files(&body);
    if files.is_empty() {
        anyhow::bail!("the source of {tag} has none");
    }
    let partial = folder.join("draft-vocab.partial");
    std::fs::create_dir_all(&partial).with_context(|| format!("creating {}", partial.display()))?;
    for file in &files {
        fetch_to(client, file, &partial.join(&file.name), |_| {}).await?;
    }
    let target = folder.join(DRAFT_VOCAB);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::rename(&partial, &target).with_context(|| format!("creating {}", target.display()))?;
    Ok(files.len())
}

/// The vocabulary files in GitHub's listing of the folder: plain `.txt`
/// names only, since each becomes a file name here.
fn vocab_files(body: &Value) -> Vec<Asset> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    body.as_array()
        .into_iter()
        .flatten()
        .filter(|f| text(f, "type") == "file")
        .map(|f| Asset {
            name: text(f, "name"),
            url: text(f, "download_url"),
            size: f.get("size").and_then(Value::as_u64).unwrap_or(0),
            digest: None,
        })
        .filter(|f| {
            f.name.ends_with(".txt")
                && !f.name.starts_with('.')
                && f.name == safe_name(&f.name)
                && !f.url.is_empty()
                && f.size <= MAX_VOCAB_BYTES
        })
        .take(MAX_VOCAB_FILES)
        .collect()
}

/// A GitHub client: GitHub refuses requests without a user agent. A server
/// that stops sending fails the request after a minute rather than holding
/// the job forever; a large download that keeps coming is not cut short.
pub(crate) fn http_client() -> Result<reqwest::Client> {
    crate::util::install_tls_provider();
    reqwest::Client::builder()
        .user_agent(concat!("easy-ares/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .context("building the HTTP client")
}

/// The releases of the repository, newest first: drafts left out, and
/// pre-releases unless the settings offer them.
pub async fn fetch_releases(settings: &AresReleaseSettings) -> Result<Vec<Release>> {
    let url = format!(
        "{}/repos/{}/releases?per_page={RELEASES_SHOWN}",
        settings.api_url.trim_end_matches('/'),
        settings.repository
    );
    let body: Value = http_client()?
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("asking {} for releases", settings.repository))?
        .error_for_status()
        .with_context(|| format!("asking {} for releases", settings.repository))?
        .json()
        .await
        .context("reading the release list")?;
    let mut releases = parse_releases(&body, settings.prereleases);
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    releases.truncate(RELEASES_SHOWN);
    Ok(releases)
}

/// GitHub's release list, read tolerantly.
pub fn parse_releases(body: &Value, prereleases: bool) -> Vec<Release> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    body.as_array()
        .into_iter()
        .flatten()
        .filter(|r| !r.get("draft").and_then(Value::as_bool).unwrap_or(false))
        .map(|r| Release {
            tag: text(r, "tag_name"),
            name: text(r, "name"),
            published_at: text(r, "published_at"),
            prerelease: r
                .get("prerelease")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            url: text(r, "html_url"),
            assets: r
                .get("assets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|a| Asset {
                    name: text(a, "name"),
                    url: text(a, "browser_download_url"),
                    size: a.get("size").and_then(Value::as_u64).unwrap_or(0),
                    digest: a.get("digest").and_then(Value::as_str).map(str::to_owned),
                })
                .filter(|a| !a.name.is_empty() && !a.url.is_empty())
                .collect(),
        })
        .filter(|r| !r.tag.is_empty() && validate_tag(&r.tag).is_ok())
        .filter(|r| prereleases || !r.prerelease)
        .collect()
}

/// Files of a release that are not a program: checksums and signatures.
fn is_side_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".sha256",
        ".sha256sum",
        ".sig",
        ".asc",
        ".txt",
        ".json",
        ".md",
        ".pem",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
        || lower.contains("sha256sums")
        || lower.contains("checksums")
}

fn arch_names(arch: &str) -> &'static [&'static str] {
    match arch {
        "x86_64" => &["x86_64", "x86-64", "amd64", "x64"],
        "aarch64" => &["aarch64", "arm64"],
        _ => &[],
    }
}

const BACKENDS: &[&str] = &["cuda", "hip", "vulkan"];

/// Archives `unpack` reads.
const ARCHIVES: &[&str] = &[".tar.gz", ".tgz"];
/// Archives and packages `unpack` cannot read: never picked.
const UNREADABLE: &[&str] = &[
    ".zip",
    ".tar.xz",
    ".txz",
    ".tar.zst",
    ".tar.bz2",
    ".7z",
    ".deb",
    ".rpm",
    ".appimage",
    ".dmg",
    ".pkg",
    ".msi",
    ".exe",
];

/// How a release file is taken: 0 an archive `unpack` reads, 1 a bare
/// program, None a format it cannot read.
fn asset_rank(name: &str) -> Option<u8> {
    let lower = name.to_ascii_lowercase();
    if ARCHIVES.iter().any(|ext| lower.ends_with(ext)) {
        Some(0)
    } else if UNREADABLE.iter().any(|ext| lower.ends_with(ext)) {
        None
    } else {
        Some(1)
    }
}

/// The asset of `release` made for `machine`: it names this OS and
/// architecture, in a form Easy-Ares can unpack (a `.tar.gz` before a bare
/// program); when several do, the one naming this backend, else one naming
/// no backend. Refused, with the assets listed, when none fits.
pub fn pick_asset<'a>(release: &'a Release, machine: &Machine) -> Result<&'a Asset> {
    let archs = arch_names(&machine.arch);
    let lower = |a: &Asset| a.name.to_ascii_lowercase();
    let mut fits: Vec<(u8, &Asset)> = release
        .assets
        .iter()
        .filter(|a| !is_side_file(&a.name))
        .filter(|a| lower(a).contains(&machine.os))
        .filter(|a| archs.iter().any(|n| lower(a).contains(n)))
        .filter_map(|a| asset_rank(&a.name).map(|rank| (rank, a)))
        .collect();
    // Stable: among files of one form, the release's order stays.
    fits.sort_by_key(|(rank, _)| *rank);
    let fits: Vec<&Asset> = fits.into_iter().map(|(_, a)| a).collect();
    let named = |backend: &str| fits.iter().copied().find(|a| lower(a).contains(backend));
    let plain = || {
        fits.iter()
            .copied()
            .find(|a| !BACKENDS.iter().any(|b| lower(a).contains(b)))
    };
    named(&machine.backend).or_else(plain).with_context(|| {
        let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
        format!(
            "release {} has no file for {} {} with {}; it has: {}",
            release.tag,
            machine.os,
            machine.arch,
            machine.backend,
            if names.is_empty() {
                "nothing".into()
            } else {
                names.join(", ")
            }
        )
    })
}

/// The SHA-256 the release gives for `asset`: GitHub's digest, else a line
/// of a checksum file of the release. Without one nothing is downloaded.
pub(crate) async fn expected_sha256(
    client: &reqwest::Client,
    release: &Release,
    asset: &Asset,
) -> Result<String> {
    if let Some(hex) = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    {
        return Ok(hex.to_ascii_lowercase());
    }
    for sums in release.assets.iter().filter(|a| {
        let lower = a.name.to_ascii_lowercase();
        lower == format!("{}.sha256", asset.name.to_ascii_lowercase())
            || lower.contains("sha256sums")
            || lower.contains("checksums")
    }) {
        let text = client
            .get(&sums.url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("downloading {}", sums.name))?
            .text()
            .await
            .with_context(|| format!("reading {}", sums.name))?;
        if let Some(hex) = sum_for(&text, &asset.name) {
            return Ok(hex);
        }
    }
    anyhow::bail!(
        "release {} gives no SHA-256 for {}, so it was not downloaded",
        release.tag,
        asset.name
    )
}

/// The checksum of `name` in `sha256sum` output (`<hex>  <name>`, `*name`
/// for binary mode); a file with a single bare checksum is taken as is.
pub fn sum_for(text: &str, name: &str) -> Option<String> {
    let is_hex = |s: &str| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit());
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    for line in &lines {
        let mut parts = line.split_whitespace();
        let (Some(sum), Some(file)) = (parts.next(), parts.next()) else {
            continue;
        };
        let file = file.trim_start_matches('*');
        let file = file.rsplit('/').next().unwrap_or(file);
        if is_hex(sum) && file == name {
            return Some(sum.to_ascii_lowercase());
        }
    }
    match lines.as_slice() {
        [only] if is_hex(only) => Some(only.to_ascii_lowercase()),
        _ => None,
    }
}

/// Unpacks `file` into `folder` (emptied first) and returns the `ares`
/// program in it. A file that is not an archive is the program itself.
pub fn unpack(file: &Path, folder: &Path) -> Result<PathBuf> {
    if folder.exists() {
        std::fs::remove_dir_all(folder)
            .with_context(|| format!("emptying {}", folder.display()))?;
    }
    std::fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let program = if asset_rank(&name) == Some(0) {
        let reader =
            std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(reader));
        archive.set_preserve_permissions(true);
        // `unpack` keeps every entry inside `folder` (no `..`, no absolute
        // paths).
        archive
            .unpack(folder)
            .with_context(|| format!("unpacking {}", file.display()))?;
        find_program(folder)
            .with_context(|| format!("{} holds no program named ares", file.display()))?
    } else if asset_rank(&name).is_none() {
        anyhow::bail!(
            "{} is an archive or package Easy-Ares cannot unpack yet (it reads .tar.gz and bare programs)",
            file.display()
        );
    } else {
        let program = folder.join("ares");
        std::fs::copy(file, &program).with_context(|| format!("copying {}", file.display()))?;
        program
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("making {} executable", program.display()))?;
    }
    Ok(program)
}

/// The file named `ares` nearest the top of `folder`.
fn find_program(folder: &Path) -> Option<PathBuf> {
    walkdir::WalkDir::new(folder)
        .max_depth(4)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && e.file_name() == "ares")
        .min_by_key(|e| e.depth())
        .map(|e| e.into_path())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A tag as a folder name.
fn safe_name(tag: &str) -> String {
    tag.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn push_line(log: &mut VecDeque<String>, line: String) {
    if log.len() >= LOG_LINES {
        log.pop_front();
    }
    log.push_back(line);
}

pub(crate) async fn until_cancelled<T>(
    mut cancel: watch::Receiver<bool>,
    work: impl std::future::Future<Output = T>,
) -> Result<T> {
    let cancelled = async {
        while !*cancel.borrow_and_update() {
            if cancel.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        value = work => Ok(value),
        _ = cancelled => anyhow::bail!("cancelled"),
    }
}

/// `owner/name` on GitHub.
pub fn validate_repository(repository: &str) -> Result<()> {
    let ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match repository.split_once('/') {
        Some((owner, name)) if ok(owner) && ok(name) => Ok(()),
        _ => anyhow::bail!(
            "repository must be owner/name on GitHub, such as prometheion/ares, not '{repository}'"
        ),
    }
}

/// A release tag: printable, no path separators.
pub fn validate_tag(tag: &str) -> Result<()> {
    if tag.is_empty()
        || tag.len() > 100
        || tag.contains(['/', '\\'])
        || tag.contains("..")
        || tag.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        anyhow::bail!("'{tag}' is not a release tag");
    }
    Ok(())
}

/// The API address: https, or http on this machine (tests). The host is
/// compared whole: `http://localhost.example.com` is not this machine.
fn validate_api_url(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).ok();
    let ok = parsed.as_ref().is_some_and(|u| match u.scheme() {
        "https" => u.host_str().is_some(),
        "http" => matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        _ => false,
    });
    if ok {
        Ok(())
    } else {
        anyhow::bail!("api_url must be an https address, or http on this machine, not '{url}'")
    }
}

/// What was removed of the old Ares checkout.
#[derive(Debug, PartialEq)]
pub enum OldSource {
    /// No checkout, or nothing to remove.
    Nothing,
    /// Its build output (`target/`); the sources stay for a stored build.
    BuildOutput,
    /// The whole checkout.
    All,
}

/// Cleans up the Ares checkout Easy-Ares built from before it took Ares
/// from releases: `<data>/source/ares`, with its record `<state>/source.json`.
/// Only a checkout with that record (Easy-Ares wrote it) and a `.git` is
/// touched: with `--home`, `<data>/source` may be a folder of the user's.
///
/// Its `target/` (gigabytes of build output) is removed: the builds made
/// there are copies in the build store. The rest goes too, with the record,
/// unless a stored build came from it (`build_sources`), since the draft
/// vocabularies are read beside that build's source (`docs/user/draft-vocab`).
pub fn remove_old_source(
    source: &Path,
    record: &Path,
    build_sources: &[String],
) -> Result<OldSource> {
    let checkout = source.join("ares");
    if !record.is_file() || !checkout.join(".git").is_dir() {
        return Ok(OldSource::Nothing);
    }
    let canonical = checkout.canonicalize().unwrap_or_else(|_| checkout.clone());
    let used = build_sources
        .iter()
        .map(Path::new)
        .any(|path| path.starts_with(&checkout) || path.starts_with(&canonical));
    if !used {
        std::fs::remove_dir_all(&checkout)
            .with_context(|| format!("removing {}", checkout.display()))?;
        std::fs::remove_file(record).with_context(|| format!("removing {}", record.display()))?;
        // Easy-Ares made `source` for the checkout alone: gone once empty.
        let _ = std::fs::remove_dir(source);
        return Ok(OldSource::All);
    }
    let target = checkout.join("target");
    if !target.is_dir() {
        return Ok(OldSource::Nothing);
    }
    std::fs::remove_dir_all(&target).with_context(|| format!("removing {}", target.display()))?;
    Ok(OldSource::BuildOutput)
}

pub fn validate_settings(settings: &AresReleaseSettings) -> Result<()> {
    validate_repository(&settings.repository)?;
    validate_api_url(&settings.api_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            url: format!("https://example.invalid/{name}"),
            size: 1,
            digest: None,
        }
    }

    fn release(names: &[&str]) -> Release {
        Release {
            tag: "v1.0.0".into(),
            assets: names.iter().map(|n| asset(n)).collect(),
            ..Release::default()
        }
    }

    fn machine(backend: &str) -> Machine {
        Machine {
            os: "linux".into(),
            arch: "x86_64".into(),
            backend: backend.into(),
        }
    }

    #[test]
    fn the_asset_names_this_machine_and_its_backend() {
        let r = release(&[
            "ares-v1.0.0-linux-x86_64-vulkan.tar.gz",
            "ares-v1.0.0-linux-x86_64-cuda.tar.gz",
            "ares-v1.0.0-linux-aarch64-cuda.tar.gz",
            "ares-v1.0.0-macos-arm64.tar.gz",
            "SHA256SUMS",
        ]);
        assert_eq!(
            pick_asset(&r, &machine("cuda")).unwrap().name,
            "ares-v1.0.0-linux-x86_64-cuda.tar.gz"
        );
        assert_eq!(
            pick_asset(&r, &machine("vulkan")).unwrap().name,
            "ares-v1.0.0-linux-x86_64-vulkan.tar.gz"
        );
        // One file for every backend: taken whatever the GPU.
        let one = release(&["ares-linux-amd64.tar.gz", "ares-linux-amd64.tar.gz.sha256"]);
        assert_eq!(
            pick_asset(&one, &machine("vulkan")).unwrap().name,
            "ares-linux-amd64.tar.gz"
        );
        // Only a CUDA file and no NVIDIA GPU: refused, the files listed.
        let cuda = release(&["ares-linux-x86_64-cuda.tar.gz"]);
        let error = pick_asset(&cuda, &machine("vulkan"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("ares-linux-x86_64-cuda.tar.gz"), "{error}");
        assert!(pick_asset(&release(&[]), &machine("cuda")).is_err());
        // A package or an archive it cannot read is passed over for the
        // .tar.gz, whatever the order; alone, it is refused.
        let mixed = release(&[
            "ares-v1-linux-x86_64-cuda.deb",
            "ares-v1-linux-x86_64-cuda.zip",
            "ares-v1-linux-x86_64-cuda",
            "ares-v1-linux-x86_64-cuda.tar.gz",
        ]);
        assert_eq!(
            pick_asset(&mixed, &machine("cuda")).unwrap().name,
            "ares-v1-linux-x86_64-cuda.tar.gz"
        );
        let bare = release(&[
            "ares-v1-linux-x86_64-cuda.AppImage",
            "ares-v1-linux-x86_64-cuda",
        ]);
        assert_eq!(
            pick_asset(&bare, &machine("cuda")).unwrap().name,
            "ares-v1-linux-x86_64-cuda"
        );
        assert!(
            pick_asset(
                &release(&["ares-v1-linux-x86_64-cuda.deb"]),
                &machine("cuda")
            )
            .is_err()
        );
    }

    /// The files Ares' release workflow publishes (`release.yml` at e5c733a):
    /// one archive for every backend, without the version in its name.
    #[test]
    fn the_files_of_ares_release_workflow_are_taken() {
        let r = release(&["ares-linux-x86_64.tar.gz", "SHA256SUMS"]);
        for backend in ["cuda", "hip", "vulkan"] {
            assert_eq!(
                pick_asset(&r, &machine(backend)).unwrap().name,
                "ares-linux-x86_64.tar.gz"
            );
        }
        let arm = Machine {
            arch: "aarch64".into(),
            ..machine("cuda")
        };
        assert!(pick_asset(&r, &arm).is_err());
        let sum = "c".repeat(64);
        assert_eq!(
            sum_for(
                &format!("{sum}  ares-linux-x86_64.tar.gz\n"),
                "ares-linux-x86_64.tar.gz"
            ),
            Some(sum)
        );
    }

    #[test]
    fn only_plain_vocabulary_files_are_taken() {
        let file = |name: &str, kind: &str, size: u64| {
            serde_json::json!({
                "name": name, "type": kind, "size": size,
                "download_url": "https://example.invalid/x",
            })
        };
        let body = serde_json::json!([
            file("qwen35-general.txt", "file", 341_790),
            file("../evil.txt", "file", 1),
            file("a/b.txt", "file", 1),
            file(".hidden.txt", "file", 1),
            file("README.md", "file", 1),
            file("old.txt", "dir", 0),
            file("huge.txt", "file", MAX_VOCAB_BYTES + 1),
            { "name": "no-url.txt", "type": "file", "download_url": null },
        ]);
        let names: Vec<String> = vocab_files(&body).into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["qwen35-general.txt"]);
        assert!(vocab_files(&serde_json::json!({ "message": "Not Found" })).is_empty());
    }

    #[test]
    fn checksums_come_from_sha256sum_lines() {
        let sum = "a".repeat(64);
        let text = format!(
            "{}  other.tar.gz\n{sum} *ares-linux.tar.gz\n",
            "b".repeat(64)
        );
        assert_eq!(sum_for(&text, "ares-linux.tar.gz"), Some(sum.clone()));
        assert_eq!(sum_for(&text, "missing"), None);
        assert_eq!(
            sum_for(&format!("{}\n", sum.to_uppercase()), "x"),
            Some(sum)
        );
        assert_eq!(sum_for("not a sum", "x"), None);
    }

    #[test]
    fn the_release_list_is_read_tolerantly() {
        let body = serde_json::json!([
            { "tag_name": "v1.1.0-rc1", "prerelease": true, "published_at": "2026-12-20T00:00:00Z", "assets": [] },
            { "tag_name": "v1.0.0", "published_at": "2026-12-19T00:00:00Z", "html_url": "https://x",
              "assets": [{ "name": "ares-linux-x86_64.tar.gz", "browser_download_url": "https://x/a", "size": 5, "digest": "sha256:ab", "extra": 1 }] },
            { "tag_name": "draft", "draft": true },
            { "tag_name": "../evil", "assets": [] },
            "not a release"
        ]);
        let stable = parse_releases(&body, false);
        assert_eq!(stable.len(), 1);
        assert_eq!(stable[0].assets[0].digest.as_deref(), Some("sha256:ab"));
        assert_eq!(parse_releases(&body, true).len(), 2);
    }

    #[test]
    fn newer_releases_are_those_after_the_newest_stored() {
        let mut saved = Saved {
            releases: vec![
                Release {
                    tag: "v2".into(),
                    published_at: "2026-12-21".into(),
                    ..Release::default()
                },
                Release {
                    tag: "v1".into(),
                    published_at: "2026-12-01".into(),
                    ..Release::default()
                },
            ],
            ..Saved::default()
        };
        assert_eq!(saved.newer(), ["v2", "v1"]);
        saved.installed.push(Installed {
            tag: "v1".into(),
            published_at: "2026-12-01".into(),
            ..Installed::default()
        });
        assert_eq!(saved.newer(), ["v2"]);
        // v1's build was deleted: v1 is not installed any more.
        saved.installed[0].build_id = "gone".into();
        saved.keep_stored(|id| id != "gone");
        assert!(saved.installed.is_empty());
        assert_eq!(saved.newer(), ["v2", "v1"]);
    }

    #[test]
    fn settings_and_tags_are_checked() {
        assert!(validate_repository("prometheion/ares").is_ok());
        for bad in [
            "prometheion",
            "a/b/c",
            "../x",
            "a /b",
            "https://github.com/prometheion/ares",
        ] {
            assert!(validate_repository(bad).is_err(), "{bad}");
        }
        assert!(validate_tag("v1.0.0-rc.1").is_ok());
        for bad in ["", "a/b", "..", "a b"] {
            assert!(validate_tag(bad).is_err(), "{bad}");
        }
        let mut s = AresReleaseSettings::default();
        assert!(validate_settings(&s).is_ok());
        for bad in [
            "http://example.com",
            // A name that starts like this machine is not this machine.
            "http://localhost.example.com",
            "http://127.0.0.1.nip.io",
            "ftp://127.0.0.1",
            "not a url",
        ] {
            s.api_url = bad.into();
            assert!(validate_settings(&s).is_err(), "{bad}");
        }
        for good in [
            "http://127.0.0.1:9000",
            "http://localhost:9000/",
            "http://[::1]:9000",
            "https://ghe.example.com/api/v3",
        ] {
            s.api_url = good.into();
            assert!(validate_settings(&s).is_ok(), "{good}");
        }
    }

    #[test]
    fn the_old_checkout_is_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let checkout = source.join("ares");
        let record = dir.path().join("state/source.json");
        let make = || {
            std::fs::create_dir_all(checkout.join(".git")).unwrap();
            std::fs::create_dir_all(checkout.join("target/release")).unwrap();
            std::fs::write(checkout.join("target/release/ares"), "x").unwrap();
            std::fs::create_dir_all(checkout.join("docs/user/draft-vocab")).unwrap();
            std::fs::create_dir_all(record.parent().unwrap()).unwrap();
            std::fs::write(&record, "{}").unwrap();
        };
        let elsewhere = dir
            .path()
            .join("releases/v1/bin/ares")
            .to_string_lossy()
            .into_owned();
        let clean = |sources: &[String]| remove_old_source(&source, &record, sources).unwrap();
        assert_eq!(clean(&[]), OldSource::Nothing);

        // Without Easy-Ares' record the folder is not its: left alone, even
        // a git checkout named `ares` (`--home` over a folder of the user's).
        make();
        std::fs::remove_file(&record).unwrap();
        assert_eq!(clean(std::slice::from_ref(&elsewhere)), OldSource::Nothing);
        assert!(checkout.join("target/release/ares").is_file());
        // Nor a folder without a checkout in it.
        std::fs::write(&record, "{}").unwrap();
        std::fs::remove_dir_all(checkout.join(".git")).unwrap();
        assert_eq!(clean(std::slice::from_ref(&elsewhere)), OldSource::Nothing);
        assert!(checkout.is_dir());

        // A stored build came from it: only the build output goes.
        make();
        let built = checkout
            .join("target/release/ares")
            .to_string_lossy()
            .into_owned();
        assert_eq!(clean(std::slice::from_ref(&built)), OldSource::BuildOutput);
        assert!(!checkout.join("target").exists());
        assert!(checkout.join("docs/user/draft-vocab").is_dir());
        assert!(record.is_file());
        assert_eq!(clean(std::slice::from_ref(&built)), OldSource::Nothing);

        // No stored build came from it: the checkout and its record go.
        make();
        assert_eq!(clean(std::slice::from_ref(&elsewhere)), OldSource::All);
        assert!(!source.exists());
        assert!(!record.exists());
    }

    #[test]
    fn an_archive_is_unpacked_and_its_program_found() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("ares-linux-x86_64.tar.gz");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut tar = tar::Builder::new(gz);
            for (path, body) in [
                ("ares-v1/bin/ares", "#!/bin/sh\n"),
                ("ares-v1/docs/user/draft-vocab/qwen.txt", "x"),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                tar.append_data(&mut header, path, body.as_bytes()).unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
        }
        let folder = dir.path().join("v1");
        let program = unpack(&archive, &folder).unwrap();
        assert_eq!(program, folder.join("ares-v1/bin/ares"));
        assert!(
            folder
                .join("ares-v1/docs/user/draft-vocab/qwen.txt")
                .is_file()
        );
        // A bare program is the program.
        let bare = dir.path().join("ares-linux-x86_64");
        std::fs::write(&bare, "#!/bin/sh\n").unwrap();
        assert_eq!(
            unpack(&bare, &dir.path().join("v2")).unwrap(),
            dir.path().join("v2/ares")
        );
        let zip = dir.path().join("ares.zip");
        std::fs::write(&zip, "PK").unwrap();
        assert!(unpack(&zip, &dir.path().join("v3")).is_err());
    }
}
