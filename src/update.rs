//! Easy-Ares updating itself from its GitHub releases (docs/self-update.md).
//!
//! An update downloads the release's file for this installation (the
//! AppImage, or the bare program), checks its SHA-256, runs it once to see
//! that it works here and is the version it says, and renames it over the
//! file Easy-Ares was started from. Easy-Ares then stops Ares and replaces
//! itself with the new program, in the same process: a systemd unit, a menu
//! entry and the tray keep working.
//!
//! Nothing is checked or downloaded unless the user asks or turned automatic
//! updates on; those restart Easy-Ares only once it has been idle a while.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::events::EventBus;
use crate::releases::{Asset, Release};
use crate::state::AppState;
use crate::store::{AresReleaseSettings, UpdateSettings};
use crate::util::{atomic_write, now_secs};

/// This program's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set by the release workflow: this program is a published release, not a
/// build from source.
const RELEASE_BUILD: bool = option_env!("EASY_ARES_RELEASE").is_some();

/// Tells the program an update restarted whether Ares ran (`1` or `0`),
/// which then comes before `start_on_launch`.
const RESUME_ARES: &str = "EASY_ARES_RESUME_ARES";
/// Tells it that the desktop window was hidden behind the tray.
const RESUME_HIDDEN: &str = "EASY_ARES_RESUME_HIDDEN";

/// What an AppImage's launcher sets, for the program inside it only.
const APPIMAGE_ENV: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

/// How this Easy-Ares was installed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    AppImage,
    /// The bare program of a release.
    Program,
    /// Built from source (or unpacked by hand): never replaced.
    Source,
}

#[derive(Debug, Clone)]
pub struct Installation {
    pub kind: Kind,
    /// The file an update replaces, links resolved. Read once at start: after
    /// an update the running program's own path names a deleted file.
    pub path: PathBuf,
}

impl Installation {
    pub fn detect() -> Self {
        let exe = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .unwrap_or_default();
        let env_path = |key: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .and_then(|path| path.canonicalize().ok())
        };
        Self::of(exe, env_path("APPDIR"), env_path("APPIMAGE"), RELEASE_BUILD)
    }

    fn of(exe: PathBuf, appdir: Option<PathBuf>, appimage: Option<PathBuf>, release: bool) -> Self {
        // The variables are inherited: they count only when this program is
        // the one inside that AppImage.
        let path = crate::service::unit_program(exe.clone(), appdir, appimage);
        let kind = if path != exe {
            Kind::AppImage
        } else if release {
            Kind::Program
        } else {
            Kind::Source
        };
        Self { kind, path }
    }

    /// Why this installation cannot update itself, if it cannot.
    pub fn blocked(&self) -> Option<String> {
        if self.kind == Kind::Source {
            return Some(
                "This Easy-Ares was built from source, so it does not replace itself: update the \
                 checkout and build it again, or download a release"
                    .into(),
            );
        }
        let folder = self.path.parent()?;
        (!writable(folder)).then(|| {
            format!(
                "Easy-Ares may not write to {}, where it is installed: update it the way it was \
                 installed, or move it to a folder of yours",
                folder.display()
            )
        })
    }

    /// The release file this installation is replaced with. The release
    /// workflow (.github/workflows/release.yml) gives them these names.
    fn asset_name(&self) -> String {
        let arch = std::env::consts::ARCH;
        match self.kind {
            Kind::AppImage => format!("Easy-Ares-{arch}.AppImage"),
            _ => format!("easy-ares-linux-{arch}.tar.gz"),
        }
    }
}

fn writable(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(folder.as_os_str().as_bytes())
        // SAFETY: a NUL-terminated path that lives through the call.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

/// The version of a release tag, `v0.2.0` or `0.2.0`.
fn tag_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

/// The release with the highest version. Build numbers count: `0.1.0+1` is
/// an Easy-Ares fix between two Ares releases and comes after `0.1.0`.
fn newest(releases: &[Release]) -> Option<(Version, &Release)> {
    releases
        .iter()
        .filter_map(|r| Some((tag_version(&r.tag)?, r)))
        .max_by(|a, b| a.0.cmp(&b.0))
}

/// Whether to offer `found` to a program of version `current`. A build from
/// source of the same version is offered the release itself.
fn offered(found: &Version, current: &Version, release_build: bool) -> bool {
    found > current || (found == current && !release_build)
}

/// The newest release the last check found.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Found {
    pub version: String,
    pub url: String,
    pub published_at: String,
}

/// Kept across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    checked_at: Option<u64>,
    repository: String,
    latest: Option<Found>,
}

/// A check or an update under way, or the last one.
#[derive(Debug, Clone, Serialize)]
pub struct Job {
    /// `check` or `install`.
    pub kind: String,
    /// running, done, failed or cancelled.
    pub status: String,
    pub step: String,
    pub version: Option<String>,
    pub automatic: bool,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    /// Bytes downloaded, and the file's size.
    pub done: u64,
    pub total: u64,
}

struct Inner {
    saved: Saved,
    job: Option<Job>,
    cancel: Option<watch::Sender<bool>>,
    /// The version put in place and not running yet.
    ready: Option<String>,
}

pub struct Updater {
    /// `<data>/update`: the download, and the program before the last update.
    dir: PathBuf,
    state_file: PathBuf,
    pub installation: Installation,
    inner: Mutex<Inner>,
    events: EventBus,
    restart: watch::Sender<bool>,
    /// Wakes the automatic updates when they are turned on.
    wake: tokio::sync::Notify,
}

/// What the dashboard shows.
#[derive(Debug, Serialize)]
pub struct View {
    pub version: &'static str,
    /// This program is a published release.
    pub release_build: bool,
    pub kind: Kind,
    pub path: PathBuf,
    /// Why this installation cannot update itself.
    pub blocked: Option<String>,
    pub auto: bool,
    pub repository: String,
    pub checked_at: Option<u64>,
    pub latest: Option<Found>,
    pub update_available: bool,
    /// Installed; Easy-Ares runs it from its next start.
    pub ready: Option<String>,
    pub restarting: bool,
    pub job: Option<Job>,
}

/// How often the automatic updates look, and how long Easy-Ares must have
/// been idle before they restart it.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// After Easy-Ares starts, before the first look.
    pub first: Duration,
    /// Between looks for a release.
    pub check: Duration,
    /// After a look or an update that failed.
    pub retry: Duration,
    /// Between looks whether Easy-Ares is idle.
    pub tick: Duration,
    pub idle: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(60),
            check: Duration::from_secs(24 * 3600),
            retry: Duration::from_secs(6 * 3600),
            tick: Duration::from_secs(15),
            idle: Duration::from_secs(15 * 60),
        }
    }
}

impl Updater {
    pub fn open(
        dir: PathBuf,
        state_dir: &Path,
        events: EventBus,
        installation: Installation,
    ) -> Self {
        let state_file = state_dir.join("update.json");
        let saved = std::fs::read_to_string(&state_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            dir,
            state_file,
            installation,
            inner: Mutex::new(Inner {
                saved,
                job: None,
                cancel: None,
                ready: None,
            }),
            events,
            restart: watch::channel(false).0,
            wake: tokio::sync::Notify::new(),
        }
    }

    pub fn view(&self, settings: &UpdateSettings) -> View {
        let inner = self.inner.lock().unwrap();
        // A check of another repository says nothing about this one.
        let current = inner.saved.repository == settings.repository;
        let latest = inner.saved.latest.clone().filter(|_| current);
        let update_available = inner.ready.is_none()
            && latest
                .as_ref()
                .and_then(|l| Version::parse(&l.version).ok())
                .is_some_and(|found| offered(&found, &this_version(), RELEASE_BUILD));
        View {
            version: VERSION,
            release_build: RELEASE_BUILD,
            kind: self.installation.kind,
            path: self.installation.path.clone(),
            blocked: self.installation.blocked(),
            auto: settings.auto,
            repository: settings.repository.clone(),
            checked_at: inner.saved.checked_at.filter(|_| current),
            latest,
            update_available,
            ready: inner.ready.clone(),
            restarting: *self.restart.borrow(),
            job: inner.job.clone(),
        }
    }

    pub fn ready(&self) -> Option<String> {
        self.inner.lock().unwrap().ready.clone()
    }

    fn running(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.job.as_ref().is_some_and(|j| j.status == "running")
    }

    /// Asks the running check or download to stop. False when none runs.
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

    /// Stops a running job and waits a little for it to end.
    pub async fn shutdown(&self) {
        if !self.cancel() {
            return;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.running() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The automatic updates were turned on: look now, not tomorrow.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    fn announce(&self) {
        let job = self.inner.lock().unwrap().job.clone();
        self.events.send(
            "update",
            serde_json::json!({
                "kind": job.as_ref().map(|j| j.kind.clone()),
                "status": job.as_ref().map(|j| j.status.clone()),
                "step": job.as_ref().map(|j| j.step.clone()),
                "restarting": *self.restart.borrow(),
            }),
        );
    }

    fn with_job(&self, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.inner.lock().unwrap().job.as_mut() {
            f(job);
        }
    }

    fn step(&self, step: &str) {
        self.with_job(|job| job.step = step.into());
        self.announce();
    }

    fn begin(&self, kind: &str, automatic: bool) -> Result<watch::Receiver<bool>> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(job) = &inner.job
            && job.status == "running"
        {
            anyhow::bail!(
                "an Easy-Ares {} is already running; wait for it or cancel it",
                if job.kind == "check" {
                    "update check"
                } else {
                    "update"
                }
            );
        }
        let (tx, rx) = watch::channel(false);
        inner.cancel = Some(tx);
        inner.job = Some(Job {
            kind: kind.into(),
            status: "running".into(),
            step: "starting".into(),
            version: None,
            automatic,
            started_at: now_secs(),
            ended_at: None,
            error: None,
            done: 0,
            total: 0,
        });
        drop(inner);
        self.announce();
        Ok(rx)
    }

    fn finish<T>(&self, result: &Result<T>, cancelled: bool) {
        self.with_job(|job| {
            job.ended_at = Some(now_secs());
            match result {
                Ok(_) => {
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
                    tracing::warn!("updating Easy-Ares: {error:#}");
                }
            }
        });
        self.announce();
    }

    pub fn start_check(self: &Arc<Self>, settings: UpdateSettings) -> Result<()> {
        let cancel = self.begin("check", false)?;
        let this = self.clone();
        tokio::spawn(async move {
            let result = this.check(&settings, cancel.clone()).await;
            this.finish(&result, *cancel.borrow());
        });
        Ok(())
    }

    /// Finds the newest release and notes it.
    async fn check(
        &self,
        settings: &UpdateSettings,
        cancel: watch::Receiver<bool>,
    ) -> Result<Option<(Version, Release)>> {
        self.step("looking for a new release");
        let source = AresReleaseSettings {
            repository: settings.repository.clone(),
            prereleases: false,
            api_url: settings.api_url.clone(),
        };
        crate::releases::validate_settings(&source)
            .context("the [update] section of the settings file")?;
        let releases =
            crate::releases::until_cancelled(cancel, crate::releases::fetch_releases(&source))
                .await??;
        let found = newest(&releases).map(|(version, release)| (version, release.clone()));
        let text = {
            let mut inner = self.inner.lock().unwrap();
            inner.saved = Saved {
                checked_at: Some(now_secs()),
                repository: settings.repository.clone(),
                latest: found.as_ref().map(|(version, release)| Found {
                    version: version.to_string(),
                    url: release.url.clone(),
                    published_at: release.published_at.clone(),
                }),
            };
            serde_json::to_string_pretty(&inner.saved)?
        };
        atomic_write(&self.state_file, text.as_bytes())
            .with_context(|| format!("writing {}", self.state_file.display()))?;
        Ok(found)
    }

    /// The user's update: installs the newest release and restarts on it.
    pub fn start_install(self: &Arc<Self>, state: AppState) -> Result<()> {
        if let Some(why) = self.installation.blocked() {
            anyhow::bail!("{why}");
        }
        if let Some(why) = busy_with_work(&state) {
            anyhow::bail!("{why}: update Easy-Ares when it is done");
        }
        let cancel = self.begin("install", false)?;
        let this = self.clone();
        tokio::spawn(async move {
            let settings = state.store.snapshot().update;
            let result = this.install(&settings, false, cancel.clone()).await;
            this.finish(&result, *cancel.borrow());
            // Work begun during the download is not cut short: the update
            // then waits for the user's restart.
            if matches!(result, Ok(true)) && busy_with_work(&state).is_none() {
                this.request_restart();
            }
        });
        Ok(())
    }

    /// Puts the newest release in place; false when there is nothing newer.
    async fn install(
        &self,
        settings: &UpdateSettings,
        automatic: bool,
        cancel: watch::Receiver<bool>,
    ) -> Result<bool> {
        let Some((version, release)) = self.check(settings, cancel.clone()).await? else {
            if automatic {
                return Ok(false);
            }
            anyhow::bail!("{} has published no release yet", settings.repository);
        };
        // Automatic updates only go forward: a build from source may be newer
        // than the release of its version.
        if !offered(&version, &this_version(), RELEASE_BUILD || automatic) {
            return Ok(false);
        }
        if self.ready().as_deref() == Some(version.to_string().as_str()) {
            return Ok(true);
        }
        let name = self.installation.asset_name();
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == name)
            .with_context(|| {
                format!(
                    "Easy-Ares {version} has no file for this machine ({name}); see {}",
                    release.url
                )
            })?;
        self.with_job(|job| job.version = Some(version.to_string()));
        let program = self.download(&release, asset, cancel.clone()).await?;
        if *cancel.borrow() {
            anyhow::bail!("cancelled");
        }

        self.step("installing");
        let staged = self.stage(&program).await?;
        let placed = async {
            check_program(&staged, &version).await?;
            self.keep_previous()?;
            std::fs::rename(&staged, &self.installation.path)
                .with_context(|| format!("replacing {}", self.installation.path.display()))
        }
        .await;
        if placed.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        let _ = std::fs::remove_dir_all(self.dir.join("download"));
        placed?;
        if let Some(folder) = self.installation.path.parent()
            && let Ok(folder) = std::fs::File::open(folder)
        {
            let _ = folder.sync_all();
        }
        self.inner.lock().unwrap().ready = Some(version.to_string());
        tracing::info!(
            "Easy-Ares {version} is installed at {}; it runs from the next start",
            self.installation.path.display()
        );
        Ok(true)
    }

    /// Downloads the release's file, checks it, and returns the program in it.
    async fn download(
        &self,
        release: &Release,
        asset: &Asset,
        cancel: watch::Receiver<bool>,
    ) -> Result<PathBuf> {
        use crate::releases::{expected_sha256, fetch_to, http_client, until_cancelled};
        let client = http_client()?;
        let expected =
            until_cancelled(cancel.clone(), expected_sha256(&client, release, asset)).await??;
        let folder = self.dir.join("download");
        if folder.exists() {
            std::fs::remove_dir_all(&folder)
                .with_context(|| format!("emptying {}", folder.display()))?;
        }
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("creating {}", folder.display()))?;
        self.with_job(|job| job.total = asset.size);
        self.step("downloading");
        let file = folder.join(&asset.name);
        let got = until_cancelled(
            cancel,
            fetch_to(&client, asset, &file, |done| {
                self.with_job(|job| job.done = done)
            }),
        )
        .await
        .and_then(|r| r);
        let checked = got.and_then(|got| {
            if got.eq_ignore_ascii_case(&expected) {
                return Ok(());
            }
            anyhow::bail!(
                "{} is not the file the release lists: SHA-256 {got}, expected {expected}; \
                 nothing was changed",
                asset.name
            )
        });
        if let Err(error) = checked {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(error);
        }
        if self.installation.kind == Kind::AppImage {
            return Ok(file);
        }
        let unpacked = folder.join("unpacked");
        tokio::task::spawn_blocking(move || unpack_program(&file, &unpacked))
            .await
            .context("unpacking")?
    }

    /// Copies the new program beside the one it replaces, so putting it in
    /// place is one rename on one file system.
    async fn stage(&self, program: &Path) -> Result<PathBuf> {
        let target = &self.installation.path;
        let name = target
            .file_name()
            .context("the installed program has no name")?;
        let mut hidden = OsString::from(".");
        hidden.push(name);
        hidden.push(".new");
        let staged = target.with_file_name(hidden);
        let (from, to) = (program.to_owned(), staged.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            use std::os::unix::fs::PermissionsExt;
            let result = std::fs::copy(&from, &to)
                .and_then(|_| std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)))
                .and_then(|()| std::fs::File::open(&to)?.sync_all())
                .with_context(|| format!("writing {}", to.display()));
            if result.is_err() {
                let _ = std::fs::remove_file(&to);
            }
            result
        })
        .await
        .context("copying the new program")??;
        Ok(staged)
    }

    fn previous(&self) -> PathBuf {
        self.dir.join("previous")
    }

    /// Keeps the program an update replaces, to go back to by hand.
    fn keep_previous(&self) -> Result<()> {
        let kept = self.previous();
        std::fs::copy(&self.installation.path, &kept)
            .map(|_| ())
            .with_context(|| {
                format!(
                    "keeping a copy of {} in {}",
                    self.installation.path.display(),
                    kept.display()
                )
            })
    }

    /// Asks the server to stop and start again on the installed update.
    pub fn request_restart(&self) {
        self.restart.send_replace(true);
        self.announce();
    }

    pub fn restart_wanted(&self) -> bool {
        *self.restart.borrow()
    }

    /// Completes when a restart is asked for.
    pub async fn restart_requested(&self) {
        let mut restart = self.restart.subscribe();
        // The sender lives as long as `self`.
        let _ = restart.wait_for(|wanted| *wanted).await;
    }

    /// How to start again, taken before Ares is stopped.
    pub fn relaunch(&self, ares_ran: bool) -> Relaunch {
        Relaunch {
            program: self.installation.path.clone(),
            previous: self.previous(),
            ares_ran,
            hidden: false,
        }
    }

    /// The automatic updates, for as long as Easy-Ares runs. They look once
    /// a day while turned on, and restart once nothing was going on for a
    /// while.
    pub async fn run_automatic(self: Arc<Self>, state: AppState, timing: Timing) {
        use tokio::time::Instant;
        if self.installation.blocked().is_some() {
            return;
        }
        let mut look_at = Instant::now() + timing.first;
        let mut quiet_since = Instant::now();
        let mut used = usage(&state);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(timing.tick) => {}
                _ = self.wake.notified() => look_at = Instant::now(),
            }
            let now = usage(&state);
            if now != used || busy(&state).is_some() {
                used = now;
                quiet_since = Instant::now();
            }
            let settings = state.store.snapshot().update;
            if !settings.auto || self.running() {
                continue;
            }
            if self.ready().is_some() && quiet_since.elapsed() >= timing.idle {
                tracing::info!("restarting on the Easy-Ares update: nothing was going on");
                self.request_restart();
                return;
            }
            if Instant::now() < look_at {
                continue;
            }
            let Ok(cancel) = self.begin("install", true) else {
                continue;
            };
            let result = self.install(&settings, true, cancel.clone()).await;
            self.finish(&result, *cancel.borrow());
            look_at = Instant::now()
                + if result.is_ok() {
                    timing.check
                } else {
                    timing.retry
                };
        }
    }
}

/// Work a restart would cut short, that is not a request.
pub fn busy_with_work(state: &AppState) -> Option<String> {
    if state.maintenance.busy() || state.tests.running().is_some() {
        return Some("a test run is under way".into());
    }
    if state.releases.running() {
        return Some("an Ares release is being checked or downloaded".into());
    }
    state
        .operations()
        .iter()
        .find(|o| o.status == "running")
        .map(|o| format!("Easy-Ares is busy ({}: {})", o.kind, o.message))
}

/// Anything a restart would cut short, requests and loads too.
fn busy(state: &AppState) -> Option<String> {
    if state.active_requests() > 0 {
        return Some("requests are running".into());
    }
    let models = state.stats.latest().map(|s| s.models).unwrap_or_default();
    if models
        .iter()
        .any(|m| m.sequences > 0 || m.status == "loading")
    {
        return Some("a model is working or loading".into());
    }
    busy_with_work(state)
}

/// Grows with every request, so a short one between two looks counts.
fn usage(state: &AppState) -> u64 {
    let models = state.stats.latest().map(|s| s.models).unwrap_or_default();
    models
        .iter()
        .map(|m| m.requests_finished_total + m.prompt_tokens_total)
        .sum()
}

fn this_version() -> Version {
    Version::parse(VERSION).expect("Cargo checks the package version")
}

/// The `easy-ares` program of a release's `.tar.gz`.
fn unpack_program(file: &Path, folder: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    let reader =
        std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    // `unpack` keeps every entry inside `folder`.
    tar::Archive::new(flate2::read::GzDecoder::new(reader))
        .unpack(folder)
        .with_context(|| format!("unpacking {}", file.display()))?;
    walkdir::WalkDir::new(folder)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
        .find(|e| e.file_type().is_file() && e.file_name() == "easy-ares")
        .map(|e| e.into_path())
        .with_context(|| format!("{} holds no program named easy-ares", file.display()))
}

/// Runs the new program for its version: one that does not run here (a newer
/// glibc, a missing WebKitGTK) must not replace one that does.
async fn check_program(program: &Path, version: &Version) -> Result<()> {
    let mut tries = 0;
    let output = loop {
        let mut command = tokio::process::Command::new(program);
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        for key in APPIMAGE_ENV {
            command.env_remove(key);
        }
        match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
            // A child being started elsewhere holds the file open for writing
            // for a moment.
            Ok(Err(error))
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 =>
            {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(output) => break output.context("running the new Easy-Ares")?,
            Err(_) => anyhow::bail!("the new Easy-Ares did not answer; nothing was changed"),
        }
    };
    if !output.status.success() {
        anyhow::bail!(
            "the new Easy-Ares does not run on this machine, so nothing was changed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let said = String::from_utf8_lossy(&output.stdout);
    if said.trim() != format!("easy-ares {version}") {
        anyhow::bail!(
            "the downloaded program says it is '{}', not Easy-Ares {version}; nothing was changed",
            said.trim()
        );
    }
    Ok(())
}

/// How Easy-Ares starts again after an update.
#[derive(Debug, Clone)]
pub struct Relaunch {
    program: PathBuf,
    previous: PathBuf,
    ares_ran: bool,
    /// The desktop window was hidden behind the tray.
    pub hidden: bool,
}

impl Relaunch {
    /// Replaces this process with the updated program, with the arguments it
    /// was started with. Returns only when that failed, also for the program
    /// from before the update, which is put back then.
    pub fn run(&self) -> anyhow::Error {
        tracing::info!("starting {} again", self.program.display());
        let error = self.exec();
        tracing::error!("starting the updated Easy-Ares: {error}");
        let back = self.program.with_extension("previous");
        let restored = std::fs::copy(&self.previous, &back)
            .and_then(|_| std::fs::rename(&back, &self.program));
        if restored.is_ok() {
            self.exec();
        }
        anyhow::Error::new(error).context(format!(
            "starting {} after the update; start Easy-Ares again by hand",
            self.program.display()
        ))
    }

    fn exec(&self) -> std::io::Error {
        use std::os::unix::process::CommandExt;
        // Nothing open here may stay open in the new program: the listener,
        // the settings lock, and what keeps an AppImage's old mount alive.
        // SAFETY: it only marks descriptors to be closed by the exec.
        unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            );
        }
        let mut command = std::process::Command::new(&self.program);
        command.args(std::env::args_os().skip(1));
        for key in APPIMAGE_ENV {
            command.env_remove(key);
        }
        command.env(RESUME_ARES, if self.ares_ran { "1" } else { "0" });
        if self.hidden {
            command.env(RESUME_HIDDEN, "1");
        } else {
            command.env_remove(RESUME_HIDDEN);
        }
        command.exec()
    }
}

/// After an update's restart: whether Ares ran before it.
pub fn resumed_ares() -> Option<bool> {
    match std::env::var(RESUME_ARES).ok()?.as_str() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

/// After an update's restart: whether the window was hidden before it.
pub fn resumed_hidden() -> bool {
    std::env::var_os(RESUME_HIDDEN).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn the_highest_version_is_the_newest_with_its_build_number() {
        let release = |tag: &str| Release {
            tag: tag.into(),
            ..Release::default()
        };
        let releases = [
            "v0.1.0",
            "v0.1.0+2",
            "v0.1.0+10",
            "nightly",
            "v0.1.0-rc.1",
            "0.0.9",
        ]
        .map(release);
        assert_eq!(newest(&releases).unwrap().1.tag, "v0.1.0+10");
        let next = ["v0.1.0+10", "v0.1.1"].map(release);
        assert_eq!(newest(&next).unwrap().1.tag, "v0.1.1");
        assert!(newest(&[release("nightly")]).is_none());
    }

    #[test]
    fn only_a_newer_release_is_offered_or_the_release_of_a_source_build() {
        assert!(offered(&version("0.2.0"), &version("0.1.0"), true));
        assert!(offered(&version("0.1.0+1"), &version("0.1.0"), true));
        assert!(!offered(&version("0.1.0"), &version("0.1.0"), true));
        assert!(!offered(&version("0.1.0"), &version("0.1.0+1"), true));
        assert!(offered(&version("0.1.0"), &version("0.1.0"), false));
        assert!(!offered(&version("0.1.0"), &version("0.2.0"), false));
    }

    #[test]
    fn an_appimage_updates_its_file_and_a_source_build_nothing() {
        let inside = PathBuf::from("/tmp/.mount_EasyAr1/usr/bin/easy-ares");
        let appdir = Some(PathBuf::from("/tmp/.mount_EasyAr1"));
        let file = PathBuf::from("/home/u/Apps/Easy-Ares-x86_64.AppImage");
        let installed = Installation::of(inside, appdir.clone(), Some(file.clone()), true);
        assert_eq!((installed.kind, &installed.path), (Kind::AppImage, &file));

        // A shell inside another AppImage hands its variables down.
        let exe = PathBuf::from("/home/u/bin/easy-ares");
        let program = Installation::of(exe.clone(), appdir.clone(), Some(file.clone()), true);
        assert_eq!((program.kind, &program.path), (Kind::Program, &exe));
        let source = Installation::of(exe, appdir, Some(file), false);
        assert_eq!(source.kind, Kind::Source);
        assert!(source.blocked().unwrap().contains("built from source"));
    }

    #[test]
    fn a_program_in_a_folder_of_the_system_is_left_alone() {
        // Root may write anywhere.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let installed = Installation {
            kind: Kind::Program,
            path: "/usr/bin/easy-ares".into(),
        };
        assert!(installed.blocked().unwrap().contains("/usr/bin"));
        let own = Installation {
            kind: Kind::Program,
            path: std::env::temp_dir().join("easy-ares"),
        };
        assert_eq!(own.blocked(), None);
    }
}
