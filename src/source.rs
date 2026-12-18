//! Ares from its source: a checkout of the Ares repository that Easy-Ares
//! keeps, updates on request and builds with the machine's own Rust and CUDA
//! toolchains. A finished build is stored in the build store
//! (`src/builds.rs`) like any other; it is not switched to by itself, except
//! when there is no build to run yet.
//!
//! This is the `experimental` update channel, and until Ares publishes
//! releases the only way Easy-Ares gets Ares: it never runs an Ares
//! installed elsewhere (docs/updates.md). The
//! checkout lives next to the stored builds
//! (`~/.local/share/easy-ares/source/ares`); `target/` inside it keeps the
//! compiler's work between builds, so a build after a small update is quick.
//!
//! The tools are the user's: `git`, `cargo` (rustup picks the toolchain the
//! Ares repository names), the CUDA toolkit and `glslc`. A desktop launcher
//! often starts programs without the shell's `PATH`, so the usual places of
//! each tool are searched too and added to the build's `PATH`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

use crate::events::EventBus;
use crate::util::{atomic_write, now_secs};

/// Lines of build output kept for the dashboard.
const LOG_LINES: usize = 400;
/// Commits listed after a check.
const COMMITS_SHOWN: usize = 50;

/// One commit of the branch.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Commit {
    /// The short hash, as `ares --version` names it.
    pub id: String,
    pub hash: String,
    pub at: u64,
    pub subject: String,
}

/// What the last check found, kept across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Checked {
    pub at: Option<u64>,
    pub repository: String,
    pub branch: String,
    /// The newest commit of the branch.
    pub latest: Option<Commit>,
    /// Commits of the branch after the last one built here, newest first.
    pub new_commits: Vec<Commit>,
    /// The last commit built here, and the stored build it gave.
    pub built: Option<Commit>,
    pub built_build: Option<String>,
    pub built_at: Option<u64>,
    /// How many crates cargo compiled (or found up to date) in the last
    /// build: the next build's progress counts towards it.
    pub built_units: Option<u64>,
}

/// How far a check or build has come, for a progress bar.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Progress {
    /// `fetch` (git), `build` (cargo) or `store`.
    pub phase: String,
    /// Fetch: per cent of the download. Build: crates compiled so far.
    pub done: u64,
    /// Fetch: 100. Build: the crates expected, from the last build or else
    /// the packages in `Cargo.lock`; an estimate, so `done` may pass it.
    pub total: u64,
}

/// A check or a build under way, or the last one.
#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    /// `check` or `build`.
    pub kind: String,
    /// running, done, failed or cancelled.
    pub status: String,
    /// What it does now, in a few words.
    pub step: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    /// The commit being built.
    pub commit: Option<Commit>,
    /// The stored build a finished build gave.
    pub build_id: Option<String>,
    /// Whether that build became the one Ares runs (only when none was).
    pub activated: bool,
    /// None until the job fetches or builds.
    pub progress: Option<Progress>,
    pub log: VecDeque<String>,
}

/// A tool the build needs, and where it was found.
#[derive(Debug, Clone, Serialize)]
pub struct Tool {
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
    /// Why the build needs it, and how to get it, for a missing tool.
    pub hint: String,
    pub required: bool,
}

struct Inner {
    checked: Checked,
    job: Option<Job>,
    cancel: Option<watch::Sender<bool>>,
    /// The last tool report and when it was made: `--version` of four tools
    /// is too slow to run on every refresh of the dashboard.
    tools: Option<(std::time::Instant, Vec<Tool>)>,
    /// The last branch list: when, of which repository, and the names.
    branches: Option<(std::time::Instant, String, Vec<String>)>,
}

/// How long a branch list is reused.
const BRANCHES_FRESH: std::time::Duration = std::time::Duration::from_secs(60);
/// How long `git ls-remote` may take.
const BRANCHES_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a tool report is reused.
const TOOLS_FRESH: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a stopped git or cargo gets to end before it is killed.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

pub struct Source {
    /// The folder holding the checkout (`<data>/source`).
    dir: PathBuf,
    state_file: PathBuf,
    inner: Mutex<Inner>,
    events: EventBus,
}

impl Source {
    pub fn open(dir: PathBuf, state_dir: &Path, events: EventBus) -> Self {
        let state_file = state_dir.join("source.json");
        let checked = std::fs::read_to_string(&state_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            dir,
            state_file,
            inner: Mutex::new(Inner {
                checked,
                job: None,
                cancel: None,
                tools: None,
                branches: None,
            }),
            events,
        }
    }

    /// The Ares checkout.
    pub fn checkout(&self) -> PathBuf {
        self.dir.join("ares")
    }

    /// Stops a running check or build and waits for it to end, so no git or
    /// cargo outlives Easy-Ares.
    pub async fn shutdown(&self) {
        if !self.cancel() {
            return;
        }
        let deadline = tokio::time::Instant::now() + STOP_GRACE * 2;
        while self.running() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if self.running() {
            tracing::warn!("the Ares build did not stop in time");
        }
    }

    pub fn checked(&self) -> Checked {
        self.inner.lock().unwrap().checked.clone()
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

    /// Asks the running check or build to stop. False when none runs.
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

    /// Starts a job of `kind`; refused while another runs.
    fn begin(&self, kind: &str) -> Result<(String, watch::Receiver<bool>)> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(job) = &inner.job
            && job.status == "running"
        {
            anyhow::bail!(
                "an Ares {} is already running; wait for it or cancel it",
                job.kind
            );
        }
        let id = crate::util::operation_id();
        let (tx, rx) = watch::channel(false);
        inner.cancel = Some(tx);
        // A tool installed since the last report shows once the job ran.
        inner.tools = None;
        inner.job = Some(Job {
            id: id.clone(),
            kind: kind.into(),
            status: "running".into(),
            step: "starting".into(),
            started_at: now_secs(),
            ended_at: None,
            error: None,
            commit: None,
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
            "source",
            serde_json::json!({
                "kind": job.as_ref().map(|j| j.kind.clone()),
                "status": job.as_ref().map(|j| j.status.clone()),
                "step": job.as_ref().map(|j| j.step.clone()),
            }),
        );
    }

    fn step(&self, step: &str) {
        if let Some(job) = self.inner.lock().unwrap().job.as_mut() {
            job.step = step.into();
            push_line(&mut job.log, format!("== {step}"));
        }
        self.announce();
    }

    fn line(&self, line: String) {
        if let Some(job) = self.inner.lock().unwrap().job.as_mut() {
            if let Some(progress) = job.progress.as_mut()
                && progress.phase == "fetch"
                && let Some(percent) = git_percent(&line)
            {
                progress.done = progress.done.max(percent);
            }
            push_line(&mut job.log, line);
        }
    }

    /// Starts a phase of the job's progress.
    fn phase(&self, phase: &str, total: u64) {
        if let Some(job) = self.inner.lock().unwrap().job.as_mut() {
            job.progress = Some(Progress {
                phase: phase.into(),
                done: 0,
                total,
            });
        }
    }

    /// One more crate compiled, or found up to date.
    fn unit_built(&self) {
        if let Some(job) = self.inner.lock().unwrap().job.as_mut()
            && let Some(progress) = job.progress.as_mut()
            && progress.phase == "build"
        {
            progress.done += 1;
        }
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
        let checked = self.checked();
        atomic_write(
            &self.state_file,
            serde_json::to_string_pretty(&checked)?.as_bytes(),
        )
        .with_context(|| format!("writing {}", self.state_file.display()))
    }

    /// Fetches the branch and lists the commits not built yet. Clones the
    /// repository the first time.
    pub fn start_check(self: &Arc<Self>, repository: String, branch: String) -> Result<String> {
        let (id, cancel) = self.begin("check")?;
        let this = self.clone();
        tokio::spawn(async move {
            let result = this.check(&repository, &branch, cancel.clone()).await;
            this.finish(&result, *cancel.borrow());
        });
        Ok(id)
    }

    async fn check(
        &self,
        repository: &str,
        branch: &str,
        cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        let tools = ToolPaths::find().await;
        let git = tools.require("git")?;
        let latest = self.fetch(&git, repository, branch, cancel).await?;
        let built = self.checked().built;
        let new_commits = self.new_commits(&git, built.as_ref(), &latest).await?;
        {
            let mut inner = self.inner.lock().unwrap();
            let checked = &mut inner.checked;
            checked.at = Some(now_secs());
            checked.repository = repository.into();
            checked.branch = branch.into();
            checked.latest = Some(latest.clone());
            checked.new_commits = new_commits;
            if let Some(job) = inner.job.as_mut() {
                job.commit = Some(latest);
            }
        }
        self.save()
    }

    /// Clones the repository or fetches the branch, and returns its newest
    /// commit. The checkout is not moved to it.
    async fn fetch(
        &self,
        git: &Path,
        repository: &str,
        branch: &str,
        cancel: watch::Receiver<bool>,
    ) -> Result<Commit> {
        validate_ref(branch)?;
        validate_repository(repository)?;
        let checkout = self.checkout();
        if !checkout.join(".git").is_dir() {
            std::fs::create_dir_all(&self.dir)
                .with_context(|| format!("creating {}", self.dir.display()))?;
            if checkout.exists() {
                anyhow::bail!(
                    "{} exists but is not a git checkout; move it away and check again",
                    checkout.display()
                );
            }
            self.step(&format!("cloning {repository}"));
            self.phase("fetch", 100);
            let mut command = tokio::process::Command::new(git);
            command
                .args(["clone", "--progress", "--branch", branch, "--", repository])
                .arg(&checkout)
                .current_dir(&self.dir);
            self.run(
                command,
                cancel.clone(),
                &ToolPaths::default(),
                &BTreeMap::new(),
            )
            .await
            .context("git clone failed")?;
        } else {
            self.step(&format!("fetching {branch} from {repository}"));
            self.phase("fetch", 100);
            let mut command = tokio::process::Command::new(git);
            command
                .args(["fetch", "--progress", "--", repository, branch])
                .current_dir(&checkout);
            self.run(
                command,
                cancel.clone(),
                &ToolPaths::default(),
                &BTreeMap::new(),
            )
            .await
            .context("git fetch failed")?;
        }
        let rev = if checkout.join(".git/FETCH_HEAD").is_file() {
            "FETCH_HEAD"
        } else {
            "HEAD"
        };
        let mut list = self.commits(git, &format!("-1 {rev}")).await?;
        list.pop()
            .with_context(|| format!("{branch} of {repository} has no commits"))
    }

    /// The commits up to `latest` that came after `built`, newest first.
    async fn new_commits(
        &self,
        git: &Path,
        built: Option<&Commit>,
        latest: &Commit,
    ) -> Result<Vec<Commit>> {
        match built {
            Some(built) if built.hash == latest.hash => Ok(Vec::new()),
            Some(built) => {
                let range = format!("{}..{}", built.hash, latest.hash);
                match self.commits(git, &range).await {
                    Ok(list) => Ok(list),
                    // The built commit left the branch (a force push): list
                    // the newest commits instead.
                    Err(_) => self.commits(git, &latest.hash).await,
                }
            }
            None => self.commits(git, &latest.hash).await,
        }
    }

    /// `git log` of `range` (newest first, at most [`COMMITS_SHOWN`]).
    async fn commits(&self, git: &Path, range: &str) -> Result<Vec<Commit>> {
        let mut command = tokio::process::Command::new(git);
        clean_appimage_env(&mut command);
        let output = command
            .args([
                "log",
                &format!("--max-count={COMMITS_SHOWN}"),
                "--format=%H%x09%h%x09%ct%x09%s",
            ])
            .args(range.split_whitespace())
            .arg("--")
            .current_dir(self.checkout())
            .stdin(Stdio::null())
            .output()
            .await
            .context("running git log")?;
        if !output.status.success() {
            anyhow::bail!(
                "git log {range}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(parse_log(&String::from_utf8_lossy(&output.stdout)))
    }

    /// Fetches the branch, moves the checkout to its newest commit (or to
    /// `commit`), builds Ares and stores the program.
    pub fn start_build(
        self: &Arc<Self>,
        state: crate::state::AppState,
        commit: Option<String>,
    ) -> Result<String> {
        if let Some(commit) = &commit {
            validate_commit(commit)?;
        }
        let (id, cancel) = self.begin("build")?;
        let this = self.clone();
        tokio::spawn(async move {
            let result = this.build(&state, commit, cancel.clone()).await;
            this.finish(&result, *cancel.borrow());
            if result.is_ok() {
                state
                    .events
                    .send("builds", serde_json::json!({ "built": true }));
            }
        });
        Ok(id)
    }

    async fn build(
        &self,
        state: &crate::state::AppState,
        commit: Option<String>,
        cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        let data = state.store.snapshot();
        let source = &data.ares.source;
        let tools = ToolPaths::find().await;
        let git = tools.require("git")?;
        let cargo = tools.require("cargo")?;
        let latest = self
            .fetch(&git, &source.repository, &source.branch, cancel.clone())
            .await?;
        let target = commit.unwrap_or_else(|| latest.hash.clone());

        self.step(&format!("checking out {}", short(&target)));
        let mut command = tokio::process::Command::new(&git);
        command
            .args(["checkout", "--force", "--detach", &target, "--"])
            .current_dir(self.checkout());
        self.run(command, cancel.clone(), &tools, &BTreeMap::new())
            .await
            .context("git checkout failed")?;
        let head = self
            .commits(&git, "-1 HEAD")
            .await?
            .pop()
            .context("the checkout has no HEAD commit")?;
        if let Some(job) = self.inner.lock().unwrap().job.as_mut() {
            job.commit = Some(head.clone());
        }

        self.step(&format!(
            "building Ares {} (cargo build --release; the first build takes a while)",
            head.id
        ));
        let expected = self
            .checked()
            .built_units
            .filter(|n| *n > 0)
            .unwrap_or_else(|| lock_packages(&self.checkout()));
        self.phase("build", expected);
        let mut command = tokio::process::Command::new(&cargo);
        command
            .args(["build", "--release", "--locked", "--bin", "ares"])
            // cargo names the program it made on stdout, wherever a target,
            // profile or target folder put it.
            .arg("--message-format=json-render-diagnostics")
            .args(&source.cargo_args)
            .current_dir(self.checkout())
            // The compiler's work stays in the checkout, not in the user's own
            // CARGO_TARGET_DIR; the source settings' env may still set one.
            .env("CARGO_TARGET_DIR", self.checkout().join("target"))
            .env("CARGO_TERM_COLOR", "never")
            .env("CARGO_TERM_PROGRESS_WHEN", "never");
        let made = self
            .run(command, cancel.clone(), &tools, &source.env)
            .await
            .context("cargo build failed; the log above has the compiler's message")?;
        let binary = made
            .into_iter()
            .next_back()
            .context("cargo built nothing named ares; check the build arguments")?;

        let units = self
            .job()
            .and_then(|job| job.progress)
            .filter(|p| p.phase == "build" && p.done > 0)
            .map(|p| p.done);
        self.step("storing the build");
        self.phase("store", 1);
        // Looked at before this build is stored: with nothing to run yet, the
        // new build becomes the one Ares runs.
        let none_active = state.builds.current_binary().is_none();
        let record = state
            .builds
            .import(
                &binary.to_string_lossy(),
                &data.ares.working_dir,
                &state.store.paths.state_dir,
            )
            .await
            .context("storing the new Ares build")?;
        if record.label.is_empty() {
            let _ = state
                .builds
                .set_label(&record.id, &format!("{} {}", source.branch, head.id));
        }
        // The first build is the one Ares runs; later ones wait for the user
        // to switch (docs/ares-builds.md §3).
        let activated = none_active;
        if activated {
            state.builds.set_active(&record.id)?;
        }
        // The configurations as they are now: one may have been pinned to a
        // build while this one compiled.
        let saved = crate::builds::saved(&state.store.snapshot().configs);
        state.builds.prune(&saved);
        // What the branch holds after this build: the commits after it.
        let new_commits = self.new_commits(&git, Some(&head), &latest).await?;
        {
            let mut inner = self.inner.lock().unwrap();
            if let Some(job) = inner.job.as_mut() {
                job.build_id = Some(record.id.clone());
                job.activated = activated;
                push_line(&mut job.log, format!("stored as {}", record.name()));
            }
            let checked = &mut inner.checked;
            checked.built = Some(head.clone());
            checked.built_build = Some(record.id.clone());
            checked.built_at = Some(now_secs());
            if units.is_some() {
                checked.built_units = units;
            }
            // The build fetched the branch, so it is a check as well.
            checked.at = Some(now_secs());
            checked.repository = source.repository.clone();
            checked.branch = source.branch.clone();
            checked.latest = Some(latest);
            checked.new_commits = new_commits;
        }
        self.save()
    }

    /// Runs `command`, its output into the job's log, until it ends or the
    /// job is cancelled (the whole process group is stopped then). Returns
    /// the programs named `ares` that cargo reported making, from its JSON
    /// messages on stdout; those lines are not logged. `env` is the build
    /// variables of the source settings.
    async fn run(
        &self,
        mut command: tokio::process::Command,
        mut cancel: watch::Receiver<bool>,
        tools: &ToolPaths,
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<PathBuf>> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env(
                "PATH",
                tools.path_var(env.get("PATH").map(std::ffi::OsStr::new)),
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        // ssh asks for a host key or passphrase on the terminal, which nobody
        // sees here; it fails at once instead.
        if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        clean_appimage_env(&mut command);
        // The user's build variables come last, so nothing above undoes them
        // (an LD_LIBRARY_PATH for CUDA under the AppImage); their PATH comes
        // first in the one above, before the tools' folders.
        for (key, value) in env.iter().filter(|(key, _)| *key != "PATH") {
            command.env(key, value);
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().context("starting the command")?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let lines = async {
            let mut made = Vec::new();
            let mut out = stdout.map(|s| BufReader::new(s).split(b'\n'));
            let mut err = stderr.map(|s| BufReader::new(s).split(b'\n'));
            loop {
                let next = tokio::select! {
                    line = async { match out.as_mut() { Some(o) => o.next_segment().await, None => std::future::pending().await } } => (line, true),
                    line = async { match err.as_mut() { Some(e) => e.next_segment().await, None => std::future::pending().await } } => (line, false),
                };
                match next {
                    (Ok(Some(bytes)), from_stdout) => {
                        if from_stdout && let Some(message) = cargo_message(&bytes) {
                            if message.artifact {
                                self.unit_built();
                            }
                            made.extend(message.made);
                            continue;
                        }
                        // git writes its progress with carriage returns.
                        let text = String::from_utf8_lossy(&bytes);
                        if let Some(last) = text.rsplit('\r').find(|s| !s.trim().is_empty()) {
                            self.line(last.trim_end().to_owned());
                        }
                    }
                    (_, true) => out = None,
                    (_, false) => err = None,
                }
                if out.is_none() && err.is_none() {
                    break;
                }
            }
            made
        };
        let cancelled = async {
            while !*cancel.borrow_and_update() {
                if cancel.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        };
        let ended = tokio::select! {
            ended = async { let made = lines.await; (made, child.wait().await) } => Some(ended),
            _ = cancelled => None,
        };
        let Some((made, status)) = ended else {
            stop_group(pid, false);
            if tokio::time::timeout(STOP_GRACE, child.wait())
                .await
                .is_err()
            {
                stop_group(pid, true);
                let _ = child.wait().await;
            }
            anyhow::bail!("cancelled");
        };
        let status = status.context("waiting for the command")?;
        if !status.success() {
            anyhow::bail!("exited with {status}");
        }
        Ok(made)
    }

    /// The branches of `repository` (`git ls-remote --heads`), sorted; the
    /// list is reused for a minute. Names that are not valid branch names
    /// here are left out.
    pub async fn branches(&self, repository: &str) -> Result<Vec<String>> {
        validate_repository(repository)?;
        if let Some((at, repo, list)) = &self.inner.lock().unwrap().branches
            && repo == repository
            && at.elapsed() < BRANCHES_FRESH
        {
            return Ok(list.clone());
        }
        let git = ToolPaths::find().await.require("git")?;
        let mut command = tokio::process::Command::new(git);
        command
            .args(["ls-remote", "--heads", "--", repository])
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        clean_appimage_env(&mut command);
        let output = tokio::time::timeout(BRANCHES_TIMEOUT, command.output())
            .await
            .with_context(|| format!("listing the branches of {repository} took too long"))?
            .context("starting git ls-remote")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "listing the branches of {repository} failed: {}",
                stderr
                    .lines()
                    .last()
                    .unwrap_or("git ls-remote failed")
                    .trim()
            );
        }
        let list = parse_heads(&String::from_utf8_lossy(&output.stdout));
        self.inner.lock().unwrap().branches = Some((
            std::time::Instant::now(),
            repository.to_owned(),
            list.clone(),
        ));
        Ok(list)
    }

    /// The tools the build needs, found or not; the report is reused for a
    /// minute.
    pub async fn tools(&self) -> Vec<Tool> {
        if let Some((at, tools)) = &self.inner.lock().unwrap().tools
            && at.elapsed() < TOOLS_FRESH
        {
            return tools.clone();
        }
        let tools = ToolPaths::find().await.report().await;
        self.inner.lock().unwrap().tools = Some((std::time::Instant::now(), tools.clone()));
        tools
    }
}

/// Branch names from `git ls-remote --heads` output, sorted.
fn parse_heads(text: &str) -> Vec<String> {
    let mut list: Vec<String> = text
        .lines()
        .filter_map(|line| line.split('\t').nth(1))
        .filter_map(|r| r.trim().strip_prefix("refs/heads/"))
        .filter(|name| validate_ref(name).is_ok())
        .map(str::to_owned)
        .collect();
    list.sort();
    list.dedup();
    list
}

/// What one JSON message of `cargo --message-format=json` says.
#[derive(Debug, PartialEq)]
struct CargoMessage {
    /// A crate was compiled or found up to date.
    artifact: bool,
    /// The `ares` program it made, when this is that message.
    made: Option<PathBuf>,
}

/// A JSON message of `cargo --message-format=json`: None for any other line.
fn cargo_message(line: &[u8]) -> Option<CargoMessage> {
    if !line.starts_with(b"{") {
        return None;
    }
    let message: serde_json::Value = serde_json::from_slice(line).ok()?;
    message["reason"].as_str()?;
    let artifact = message["reason"] == "compiler-artifact";
    let made = (artifact && message["target"]["name"] == "ares")
        .then(|| message["executable"].as_str().map(PathBuf::from))
        .flatten();
    Some(CargoMessage { artifact, made })
}

/// The per cent of a git progress line (`Receiving objects:  45% (…)`),
/// counted over the whole download: receiving is the first 90 %, resolving
/// the deltas the rest.
fn git_percent(line: &str) -> Option<u64> {
    let (stage, rest) = line.split_once(':')?;
    let percent: u64 = rest.trim_start().split('%').next()?.trim().parse().ok()?;
    let percent = percent.min(100);
    match stage.trim_start_matches("remote: ").trim() {
        "Receiving objects" => Some(percent * 9 / 10),
        "Resolving deltas" => Some(90 + percent / 10),
        _ => None,
    }
}

/// How many packages the checkout's `Cargo.lock` names: about the number of
/// crates a first build compiles. 0 when there is no lock file.
fn lock_packages(checkout: &Path) -> u64 {
    std::fs::read_to_string(checkout.join("Cargo.lock"))
        .map(|text| text.lines().filter(|l| l.trim() == "[[package]]").count() as u64)
        .unwrap_or(0)
}

fn push_line(log: &mut VecDeque<String>, line: String) {
    if log.len() >= LOG_LINES {
        log.pop_front();
    }
    log.push_back(line);
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}

/// Stops the process group `pid` leads: SIGTERM, or SIGKILL when `kill`.
#[cfg(unix)]
fn stop_group(pid: Option<u32>, kill: bool) {
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        let signal = if kill { libc::SIGKILL } else { libc::SIGTERM };
        // SAFETY: kill(2) on the process group this command leads; no memory
        // is shared.
        unsafe {
            libc::kill(-pid, signal);
        }
    }
}

#[cfg(not(unix))]
fn stop_group(_pid: Option<u32>, _kill: bool) {}

/// An AppImage's runtime variables point into its own mount; the user's
/// tools must not see them.
fn clean_appimage_env(command: &mut tokio::process::Command) {
    if std::env::var_os("APPIMAGE").is_some() {
        for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "LD_LIBRARY_PATH"] {
            command.env_remove(key);
        }
    }
}

fn parse_log(text: &str) -> Vec<Commit> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            let hash = parts.next()?.trim();
            let id = parts.next()?.trim();
            let at = parts.next()?.trim().parse().ok()?;
            let subject = parts.next().unwrap_or("").trim();
            (!hash.is_empty()).then(|| Commit {
                id: id.into(),
                hash: hash.into(),
                at,
                subject: subject.into(),
            })
        })
        .collect()
}

/// A branch, tag or commit: no option-looking or path-escaping names.
pub fn validate_ref(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    if !ok {
        anyhow::bail!(
            "'{name}' is not a branch, tag or commit name (letters, digits, '.', '_', '-', '/')"
        );
    }
    Ok(())
}

/// A commit to build: its hash, whole or shortened. A branch name would name
/// the checkout's own stale branch, not the fetched one.
pub fn validate_commit(commit: &str) -> Result<()> {
    if !(4..=64).contains(&commit.len()) || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        anyhow::bail!("'{commit}' is not a commit hash; leave it out to build the newest commit");
    }
    Ok(())
}

/// The update channel: `experimental` builds a branch; `releases` waits for
/// Ares to publish releases.
pub fn validate_channel(channel: &str) -> Result<()> {
    match channel {
        crate::store::CHANNEL_EXPERIMENTAL => Ok(()),
        crate::store::CHANNEL_RELEASES => anyhow::bail!(
            "the releases channel is not available yet: Ares publishes no releases; \
             use experimental, which builds a branch of the repository"
        ),
        other => anyhow::bail!(
            "channel '{other}' is not an update channel: experimental, or releases once Ares \
             publishes them"
        ),
    }
}

/// An https or ssh URL of a git repository, or a local path.
pub fn validate_repository(url: &str) -> Result<()> {
    let url = url.trim();
    let ok = !url.is_empty()
        && !url.starts_with('-')
        && !url.chars().any(char::is_whitespace)
        && (url.starts_with("https://")
            || url.starts_with("ssh://")
            || url.starts_with("git@")
            || url.starts_with('/')
            || url.starts_with("file://"));
    if !ok {
        anyhow::bail!(
            "'{url}' is not a repository URL; use https://github.com/<owner>/ares, an ssh URL or a local path"
        );
    }
    Ok(())
}

/// Where each tool is, and the `PATH` the build runs with.
#[derive(Debug, Default, Clone)]
struct ToolPaths {
    found: Vec<(&'static str, Option<PathBuf>)>,
}

/// Places a desktop launcher's `PATH` often misses.
fn extra_dirs(tool: &str) -> Vec<PathBuf> {
    let home = crate::util::home_dir();
    match tool {
        "cargo" => vec![home.join(".cargo/bin")],
        "nvcc" => {
            let mut dirs = Vec::new();
            if let Some(cuda) =
                std::env::var_os("CUDA_PATH").or_else(|| std::env::var_os("CUDA_HOME"))
            {
                dirs.push(PathBuf::from(cuda).join("bin"));
            }
            dirs.extend(["/opt/cuda/bin", "/usr/local/cuda/bin"].map(PathBuf::from));
            dirs
        }
        "glslc" => vec![home.join(".local/bin"), PathBuf::from("/opt/shaderc/bin")],
        _ => Vec::new(),
    }
}

const TOOLS: [(&str, bool, &str); 4] = [
    (
        "git",
        true,
        "Fetches the Ares source. Install git with your package manager.",
    ),
    (
        "cargo",
        true,
        "Builds Ares. Install Rust with rustup (https://rustup.rs); the Ares repository picks its own toolchain version.",
    ),
    (
        "nvcc",
        false,
        "The CUDA 13 toolkit, for NVIDIA cards. Install it with your package manager (for example `cuda`), usually into /opt/cuda or /usr/local/cuda.",
    ),
    (
        "glslc",
        false,
        "Compiles the Vulkan shaders (for AMD and Intel cards). Install shaderc with your package manager.",
    ),
];

impl ToolPaths {
    async fn find() -> Self {
        let found = TOOLS
            .iter()
            .map(|(name, _, _)| {
                let path = crate::util::which(name).or_else(|| {
                    extra_dirs(name)
                        .into_iter()
                        .map(|dir| dir.join(name))
                        .find(|p| crate::util::is_executable(p))
                });
                (*name, path)
            })
            .collect();
        Self { found }
    }

    fn path(&self, name: &str) -> Option<PathBuf> {
        self.found
            .iter()
            .find(|(n, _)| *n == name)
            .and_then(|(_, p)| p.clone())
    }

    fn require(&self, name: &str) -> Result<PathBuf> {
        self.path(name).with_context(|| {
            let hint = TOOLS
                .iter()
                .find(|(n, _, _)| *n == name)
                .map(|(_, _, h)| *h)
                .unwrap_or("");
            format!("`{name}` was not found. {hint}")
        })
    }

    /// `PATH`, the process's or `first` (the source settings' own), with
    /// every found tool's folder after it.
    fn path_var(&self, first: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
        let mut dirs: Vec<PathBuf> = first
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("PATH"))
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for (_, path) in &self.found {
            if let Some(dir) = path.as_ref().and_then(|p| p.parent())
                && !dirs.iter().any(|d| d == dir)
            {
                dirs.push(dir.to_path_buf());
            }
        }
        std::env::join_paths(dirs).unwrap_or_default()
    }

    /// Every tool with its version, asked of all of them at once.
    async fn report(&self) -> Vec<Tool> {
        let reports = TOOLS.iter().map(|(name, required, hint)| async move {
            let path = self.path(name);
            let version = match &path {
                Some(path) => tool_version(path, name).await,
                None => None,
            };
            Tool {
                name: (*name).into(),
                path: path.map(|p| p.to_string_lossy().into_owned()),
                version,
                hint: (*hint).into(),
                required: *required,
            }
        });
        futures_util::future::join_all(reports).await
    }
}

/// The first line of `<tool> --version` (for nvcc, its last line names the
/// release). Run outside the checkout, so rustup does not install the Ares
/// toolchain just to answer.
async fn tool_version(path: &Path, name: &str) -> Option<String> {
    let mut command = tokio::process::Command::new(path);
    clean_appimage_env(&mut command);
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        command
            .arg("--version")
            .kill_on_drop(true)
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = if name == "nvcc" {
        text.lines().find(|l| l.contains("release"))
    } else {
        text.lines().next()
    };
    line.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_log_lines() {
        let text = "abc123def\tabc123d\t1700000000\tares-cuda: faster\tstill subject\n\nbad line\n";
        let list = parse_log(text);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "abc123d");
        assert_eq!(list[0].at, 1_700_000_000);
        assert_eq!(list[0].subject, "ares-cuda: faster\tstill subject");
    }

    #[test]
    fn a_path_of_the_source_settings_comes_before_the_tools() {
        let tools = ToolPaths {
            found: vec![
                ("cargo", Some(PathBuf::from("/home/u/.cargo/bin/cargo"))),
                ("nvcc", Some(PathBuf::from("/opt/cuda/bin/nvcc"))),
                ("git", None),
            ],
        };
        let path = tools.path_var(Some(std::ffi::OsStr::new("/opt/cuda-13/bin:/opt/cuda/bin")));
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(
            dirs,
            [
                PathBuf::from("/opt/cuda-13/bin"),
                PathBuf::from("/opt/cuda/bin"),
                PathBuf::from("/home/u/.cargo/bin"),
            ]
        );
        // Without one, the process PATH, with the tools' folders after it.
        let path = tools.path_var(None);
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert!(dirs.contains(&PathBuf::from("/home/u/.cargo/bin")));
        assert!(dirs.contains(&PathBuf::from("/opt/cuda/bin")));
    }

    #[test]
    fn refs_and_repositories_are_checked() {
        assert!(validate_ref("main").is_ok());
        assert!(validate_ref("release/v1.2").is_ok());
        assert!(validate_ref("8ec55ba8").is_ok());
        assert!(validate_ref("--upload-pack=x").is_err());
        assert!(validate_ref("a..b").is_err());
        assert!(validate_ref("a b").is_err());
        assert!(validate_ref("").is_err());
        assert!(validate_repository("https://github.com/prometheion/ares").is_ok());
        assert!(validate_repository("git@github.com:prometheion/ares.git").is_ok());
        assert!(validate_repository("/home/me/ares").is_ok());
        assert!(validate_repository("--upload-pack=x").is_err());
        assert!(validate_repository("ext::sh -c x").is_err());
        assert!(validate_repository("github.com/x").is_err());
    }

    #[test]
    fn branch_names_come_from_the_heads() {
        let text = "aaa\trefs/heads/main\nbbb\trefs/heads/feature/x\nccc\trefs/heads/-bad\nddd\trefs/tags/v1\n";
        assert_eq!(parse_heads(text), ["feature/x", "main"]);
    }

    #[test]
    fn only_the_experimental_channel_is_offered_until_ares_has_releases() {
        assert!(validate_channel("experimental").is_ok());
        let releases = validate_channel("releases").unwrap_err().to_string();
        assert!(releases.contains("not available yet"), "{releases}");
        assert!(validate_channel("nightly").is_err());
    }

    #[test]
    fn commits_to_build_are_hashes() {
        assert!(validate_commit("8ec55ba").is_ok());
        assert!(validate_commit("8ec55ba8f00d5e7a1c2b3d4e5f60718293a4b5c6").is_ok());
        assert!(validate_commit("main").is_err());
        assert!(validate_commit("abc").is_err());
        assert!(validate_commit("--upload-pack=x").is_err());
        assert!(validate_commit("").is_err());
    }

    #[test]
    fn cargo_reports_the_program_it_made() {
        let made = br#"{"reason":"compiler-artifact","target":{"name":"ares","kind":["bin"]},"executable":"/x/target/release/ares","fresh":false}"#;
        assert_eq!(
            cargo_message(made),
            Some(CargoMessage {
                artifact: true,
                made: Some(PathBuf::from("/x/target/release/ares"))
            })
        );
        // Other crates count towards the progress, but make no program.
        let library =
            br#"{"reason":"compiler-artifact","target":{"name":"ares-core"},"executable":null}"#;
        assert_eq!(
            cargo_message(library),
            Some(CargoMessage {
                artifact: true,
                made: None
            })
        );
        assert_eq!(
            cargo_message(br#"{"reason":"build-finished","success":true}"#),
            Some(CargoMessage {
                artifact: false,
                made: None
            })
        );
        // Not cargo's: logged as they are.
        assert_eq!(cargo_message(b"   Compiling ares v0.0.1"), None);
        assert_eq!(cargo_message(b"{ not json"), None);
        assert_eq!(cargo_message(br#"{"other":1}"#), None);
    }

    #[test]
    fn git_progress_counts_over_the_whole_download() {
        assert_eq!(
            git_percent("Receiving objects:  50% (500/1000), 1.2 MiB | 3 MiB/s"),
            Some(45)
        );
        assert_eq!(
            git_percent("Receiving objects: 100% (1000/1000), done."),
            Some(90)
        );
        assert_eq!(git_percent("Resolving deltas:  40% (40/100)"), Some(94));
        assert_eq!(git_percent("remote: Counting objects: 50% (5/10)"), None);
        assert_eq!(git_percent("Cloning into 'ares'..."), None);
    }

    #[test]
    fn the_lock_file_says_how_many_crates_to_expect() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(lock_packages(dir.path()), 0);
        std::fs::write(
            dir.path().join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"a\"\n\n[[package]]\nname = \"b\"\n",
        )
        .unwrap();
        assert_eq!(lock_packages(dir.path()), 2);
    }

    #[test]
    fn log_keeps_the_last_lines() {
        let mut log = VecDeque::new();
        for i in 0..LOG_LINES + 5 {
            push_line(&mut log, i.to_string());
        }
        assert_eq!(log.len(), LOG_LINES);
        assert_eq!(log.front().map(String::as_str), Some("5"));
    }
}
