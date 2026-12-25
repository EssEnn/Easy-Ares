use std::collections::VecDeque;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Mutex, broadcast, mpsc};

use crate::ares::AresClient;
use crate::events::EventBus;
use crate::store::Store;
use crate::util::now_secs;

#[derive(Debug, Clone, Serialize)]
pub struct ProcessState {
    pub status: String,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
    pub restarts: u32,
    pub last_error: Option<String>,
    pub desired: bool,
    pub version: Option<String>,
    pub last_exit: Option<i32>,
    pub updated_at: u64,
}

impl Default for ProcessState {
    fn default() -> Self {
        Self {
            status: "stopped".into(),
            pid: None,
            started_at: None,
            restarts: 0,
            last_error: None,
            desired: false,
            version: None,
            last_exit: None,
            updated_at: now_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub at: u64,
    pub stream: String,
    pub line: String,
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<SupervisorInner>,
}

struct SupervisorInner {
    store: Arc<Store>,
    builds: Arc<crate::builds::Builds>,
    state: RwLock<ProcessState>,
    op: Mutex<()>,
    logs: RwLock<VecDeque<LogLine>>,
    log_tx: broadcast::Sender<LogLine>,
    events: EventBus,
    restart_tx: mpsc::Sender<()>,
    /// Set while a test run has Ares (`bench::Maintenance`).
    claimed: std::sync::OnceLock<Arc<std::sync::atomic::AtomicBool>>,
}

impl Supervisor {
    pub fn new(store: Arc<Store>, builds: Arc<crate::builds::Builds>, events: EventBus) -> Self {
        let (log_tx, _) = broadcast::channel(2048);
        let (restart_tx, mut restart_rx) = mpsc::channel(8);
        let supervisor = Self {
            inner: Arc::new(SupervisorInner {
                store,
                builds,
                state: RwLock::new(ProcessState::default()),
                op: Mutex::new(()),
                logs: RwLock::new(VecDeque::new()),
                log_tx,
                events,
                restart_tx,
                claimed: std::sync::OnceLock::new(),
            }),
        };
        let watchdog = supervisor.clone();
        tokio::spawn(async move {
            while restart_rx.recv().await.is_some() {
                let _ = watchdog.start_if_desired().await;
            }
        });
        supervisor
    }

    /// Makes the supervisor start no Ares while `claimed` is set: a test
    /// run has Ares then, and runs one of its own.
    pub fn respect_claims(&self, claimed: Arc<std::sync::atomic::AtomicBool>) {
        let _ = self.inner.claimed.set(claimed);
    }

    /// Whether a test run has Ares now.
    fn claimed(&self) -> bool {
        self.inner
            .claimed
            .get()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn refuse_while_claimed(&self) -> Result<()> {
        if self.claimed() {
            anyhow::bail!("a test run is using Ares; wait for it or cancel it first");
        }
        Ok(())
    }

    /// The stored Ares builds this supervisor starts from.
    pub fn builds(&self) -> &Arc<crate::builds::Builds> {
        &self.inner.builds
    }

    pub fn state(&self) -> ProcessState {
        self.inner.state.read().unwrap().clone()
    }

    pub fn logs(&self, limit: usize) -> Vec<LogLine> {
        let logs = self.inner.logs.read().unwrap();
        logs.iter().rev().take(limit).rev().cloned().collect()
    }

    pub fn subscribe_logs(&self) -> broadcast::Receiver<LogLine> {
        self.inner.log_tx.subscribe()
    }

    pub fn is_running(&self) -> bool {
        self.state().pid.is_some()
    }

    fn set_state<F>(&self, f: F)
    where
        F: FnOnce(&mut ProcessState),
    {
        let mut state = self.inner.state.write().unwrap();
        f(&mut state);
        state.updated_at = now_secs();
        let value = serde_json::to_value(&*state).unwrap_or_default();
        drop(state);
        self.inner.events.send("process", value);
    }

    pub fn append_log(&self, stream: &str, line: String) {
        let entry = LogLine {
            at: now_secs(),
            stream: stream.to_owned(),
            line,
        };
        {
            let mut logs = self.inner.logs.write().unwrap();
            logs.push_back(entry.clone());
            while logs.len() > 5000 {
                logs.pop_front();
            }
        }
        let _ = self.inner.log_tx.send(entry);
    }

    pub async fn start(&self) -> Result<()> {
        let _guard = self.inner.op.lock().await;
        self.refuse_while_claimed()?;
        self.reset_crashes();
        self.start_locked().await
    }

    /// A start someone asked for begins a new count of unexpected exits, so a
    /// limit reached earlier does not keep the next crash from restarting.
    fn reset_crashes(&self) {
        self.set_state(|state| state.restarts = 0);
    }

    pub async fn stop(&self) -> Result<()> {
        let _guard = self.inner.op.lock().await;
        self.stop_locked().await
    }

    pub async fn restart(&self) -> Result<()> {
        let _guard = self.inner.op.lock().await;
        self.refuse_while_claimed()?;
        self.reset_crashes();
        self.stop_for_restart().await?;
        self.start_locked().await
    }

    /// Stops Ares and waits until it gave its GPU memory back, which can take
    /// a while after it exits: the Ares started next plans with what is free.
    async fn stop_for_restart(&self) -> Result<()> {
        let pid = self.state().pid;
        self.stop_locked().await?;
        if let Some(pid) = pid
            && let Err(message) =
                crate::bench::wait_off_gpu(&[pid], "the stopped Ares", RELEASE_WAIT).await
        {
            self.append_log("easy-ares", message);
        }
        Ok(())
    }

    /// Stop Ares, install a new preset and start it again. The order matters:
    /// a running Ares must never be left pointing at a preset file it did not
    /// read. If the new preset does not come up, restore the previous one and
    /// start it again.
    pub async fn apply(&self, new_preset: &str, build: Option<String>) -> Result<()> {
        let _guard = self.inner.op.lock().await;
        // Checked under the lock: a job that took Ares after the route's own
        // check would otherwise find this Ares started beside its own.
        self.refuse_while_claimed()?;
        self.reset_crashes();
        let paths = &self.inner.store.paths;
        let old = std::fs::read_to_string(&paths.preset).ok();
        // The previous preset goes back on the build it ran on.
        let previous = self.inner.builds.running_id();

        // 0. What no preset can fix (a key Ares refuses, a bad listen address
        //    or extra argument) is refused while the running Ares still serves:
        //    the rollback would fail on it the same way.
        let data = self.inner.store.snapshot();
        crate::preset::check_api_keys(&data)?;
        crate::preset::build_args(&data, &paths.preset, crate::preset::active_vram(&data))?;
        //    A preset the build would refuse at its start (a missing file, a
        //    bad value, an unknown architecture) is refused here too, when the
        //    build can check one (`--check-preset`).
        self.check_preset(&data, new_preset, build.as_deref())
            .await?;

        // 1. Stop first. Nothing has been written yet, so a failed stop leaves
        //    the running Ares and its preset untouched.
        self.stop_for_restart().await?;

        // 2. Keep the previous preset before replacing it, so a crash between
        //    the two writes cannot lose the only good copy.
        if let Some(old) = &old
            && let Err(error) = crate::util::atomic_write(&paths.preset_previous, old.as_bytes())
        {
            let error = anyhow::Error::new(error).context("saving the previous preset");
            return Err(self.restart_previous(error, true, previous).await);
        }
        if let Err(error) = crate::util::atomic_write(&paths.preset, new_preset.as_bytes()) {
            // The atomic write left the old preset in place; bring it back up.
            let error = anyhow::Error::new(error).context("writing the new preset");
            return Err(self.restart_previous(error, old.is_some(), previous).await);
        }

        // 3. Start the new preset on its build; on failure roll back.
        match self.start_on(build).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.append_log("easy-ares", format!("apply failed: {error}"));
                match &old {
                    Some(old) => {
                        if let Err(restore) =
                            crate::util::atomic_write(&paths.preset, old.as_bytes())
                        {
                            anyhow::bail!(
                                "{error:#}; restoring the previous preset failed: {restore}"
                            );
                        }
                        Err(self.restart_previous(error, true, previous).await)
                    }
                    None => {
                        // First apply: there is nothing to roll back to. Remove
                        // the rejected preset so a later start cannot pick it up.
                        let _ = std::fs::remove_file(&paths.preset);
                        Err(anyhow::anyhow!(
                            "{error:#}; there is no earlier preset to go back to, so Ares is stopped"
                        ))
                    }
                }
            }
        }
    }

    /// Asks the build an apply starts (`wanted`, else the active one) whether
    /// it would start on `text`: `ares --check-preset` on a copy of it beside
    /// the preset, with the model options of the start's command line and its
    /// environment. Ares reads every section and each model file's metadata
    /// and touches no device, so it runs beside the serving Ares. Its
    /// problems refuse the apply, each named by its configuration. A build
    /// without `--check-preset` (before Ares `9ff45848`), or a check that
    /// cannot run or does not finish, is skipped: the start then finds what
    /// it finds, and the apply rolls back as before.
    async fn check_preset(
        &self,
        data: &crate::store::FileData,
        text: &str,
        wanted: Option<&str>,
    ) -> Result<()> {
        let Some(binary) = self.inner.builds.binary_for(wanted) else {
            return Ok(());
        };
        let paths = &self.inner.store.paths;
        let binary_text = binary.to_string_lossy().into_owned();
        let build = match crate::capabilities::probe(
            &binary_text,
            &data.ares.working_dir,
            &paths.state_dir,
        )
        .await
        {
            Ok(build) => build,
            Err(error) => {
                self.append_log(
                    "easy-ares",
                    format!("preset not checked: probing {binary_text} failed: {error:#}"),
                );
                return Ok(());
            }
        };
        if !build.capabilities.checks_presets() {
            return Ok(());
        }
        let file = paths.preset.with_extension("check.ini");
        crate::util::atomic_write(&file, text.as_bytes())
            .with_context(|| format!("writing {} to check it", file.display()))?;
        let start = crate::preset::build_args(data, &file, crate::preset::active_vram(data))?;
        let mut args = vec![
            "--check-preset".to_owned(),
            file.to_string_lossy().into_owned(),
        ];
        args.extend(crate::capabilities::model_args(&start, &build.capabilities));
        let mut command = ares_command(&binary, &args, data);
        command.kill_on_drop(true);
        // tokio's child: the wait is not a blocking thread, and a check past
        // the deadline is killed with the dropped future.
        let outcome = tokio::time::timeout(CHECK_TIMEOUT, command.output()).await;
        let _ = std::fs::remove_file(&file);
        let label = build.identity.label();
        let output = match outcome {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => {
                self.append_log(
                    "easy-ares",
                    format!("preset not checked: running {label} --check-preset failed: {error}"),
                );
                return Ok(());
            }
            Err(_) => {
                self.append_log(
                    "easy-ares",
                    format!(
                        "preset not checked: {label} --check-preset did not finish within {} s",
                        CHECK_TIMEOUT.as_secs()
                    ),
                );
                return Ok(());
            }
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        match output.status.code() {
            Some(0) => {
                let said = String::from_utf8_lossy(&output.stdout);
                let said = said.trim().rsplit(": ").next().unwrap_or("ok");
                self.append_log("easy-ares", format!("preset checked by {label}: {said}"));
                Ok(())
            }
            Some(1) => {
                let problems = crate::preset::check_problems(text, &file, &stderr);
                let message = format!(
                    "{label} would not start on the new preset, so Ares was left as it was: {}",
                    if problems.is_empty() {
                        "it named no problem".to_owned()
                    } else {
                        problems.join("; ")
                    }
                );
                self.append_log("easy-ares", format!("apply refused: {message}"));
                anyhow::bail!("{message}")
            }
            // 2 is a command line Ares refuses: a fault of the check, not of
            // the preset.
            code => {
                self.append_log(
                    "easy-ares",
                    format!(
                        "preset not checked: {label} --check-preset exited with {}: {}",
                        code.map_or("a signal".to_owned(), |c| c.to_string()),
                        stderr.trim()
                    ),
                );
                Ok(())
            }
        }
    }

    /// Start Ares on the preset currently on disk after a failed apply and
    /// fold the outcome into the original error.
    async fn restart_previous(
        &self,
        error: anyhow::Error,
        had_previous: bool,
        build: Option<String>,
    ) -> anyhow::Error {
        if !had_previous {
            return error;
        }
        let build = build.or_else(|| self.planned_build());
        match self.start_on(build).await {
            Ok(()) => {
                anyhow::anyhow!("{error:#}; the previous preset was restored and Ares restarted")
            }
            Err(again) => anyhow::anyhow!(
                "{error:#}; the previous preset was restored but Ares failed to start: {again:#}"
            ),
        }
    }

    /// The build Ares runs for the applied configurations: the active one's.
    fn planned_build(&self) -> Option<String> {
        let data = self.inner.store.snapshot();
        crate::store::running_build(
            data.applied_configs(),
            data.active.as_deref(),
            self.inner.builds.active_id().as_deref(),
        )
    }

    async fn start_locked(&self) -> Result<()> {
        self.start_on(self.planned_build()).await
    }

    /// A start that failed before Ares ran: the state and the log say why,
    /// and nothing waits for an Ares that is not coming.
    fn start_failed(&self, error: anyhow::Error) -> anyhow::Error {
        let message = format!("{error:#}");
        self.set_state(|state| {
            state.desired = false;
            state.status = "failed".into();
            state.last_error = Some(message.clone());
        });
        self.append_log("easy-ares", message);
        error
    }

    async fn start_on(&self, wanted: Option<String>) -> Result<()> {
        if self.state().pid.is_some() {
            return Ok(());
        }
        self.refuse_while_claimed()?;
        let data = self.inner.store.snapshot();
        if !self.inner.store.paths.preset.exists() {
            anyhow::bail!("no applied configuration: press Apply & restart first");
        }
        let preset = self.inner.store.paths.preset.clone();
        // Ares runs only from a build Easy-Ares made, from its copy in the
        // build store, so a new build cannot change the program under a
        // running Easy-Ares.
        let (binary, build_id) = match self.inner.builds.run_binary(wanted.as_deref()).await {
            Ok(found) => found,
            Err(error) => return Err(self.start_failed(error)),
        };
        let binary_text = binary.to_string_lossy().into_owned();

        let version = match crate::ares::validate_binary(&binary_text, &data.ares.working_dir).await
        {
            Ok(v) => Some(v.raw),
            Err(error) => {
                self.append_log("easy-ares", format!("ares --version failed: {error}"));
                None
            }
        };

        self.set_state(|state| {
            state.status = "starting".into();
            state.last_error = None;
            state.last_exit = None;
            state.desired = true;
            state.version = version.clone();
        });

        let args =
            match crate::preset::build_args(&data, &preset, crate::preset::active_vram(&data))
                .and_then(|args| crate::preset::write_api_key_file(&data, &preset).map(|_| args))
            {
                Ok(args) => args,
                Err(error) => return Err(self.start_failed(error)),
            };
        // Never start Ares with a flag this build does not take: it would
        // exit at once with "unknown option". When the build cannot be
        // probed, its own start reports the problem.
        if let Ok(build) = crate::capabilities::probe(
            &binary_text,
            &data.ares.working_dir,
            &self.inner.store.paths.state_dir,
        )
        .await
            && let Err(error) = crate::capabilities::check_args(&args, &build)
        {
            return Err(self.start_failed(error));
        }
        self.append_log(
            "easy-ares",
            format!("starting {} {}", binary.display(), args.join(" ")),
        );

        let mut command = ares_command(&binary, &args, &data);
        let mut child = match command.spawn().context("spawning Ares") {
            Ok(child) => child,
            Err(error) => return Err(self.start_failed(error)),
        };
        let pid = child.id();
        self.inner.builds.run_started(&build_id);
        self.inner
            .events
            .send("builds", serde_json::json!({ "running": build_id }));
        self.set_state(|state| {
            state.pid = pid;
            state.started_at = Some(now_secs());
            state.status = "starting".into();
        });

        if let Some(stdout) = child.stdout.take() {
            let sup = self.clone();
            tokio::spawn(async move {
                each_line(stdout, |line| sup.append_log("stdout", line)).await;
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let sup = self.clone();
            tokio::spawn(async move {
                each_line(stderr, |line| sup.append_log("stderr", line)).await;
            });
        }

        {
            let sup = self.clone();
            tokio::spawn(async move {
                let exit = child.wait().await;
                let code = exit.as_ref().ok().and_then(|s| s.code());
                let success = exit.as_ref().map(|s| s.success()).unwrap_or(false);
                let (desired, stopping, was_running, started_at, auto_restart, max_restarts) = {
                    let state = sup.inner.state.read().unwrap();
                    (
                        state.desired,
                        state.status == "stopping",
                        state.status == "running",
                        state.started_at,
                        sup.inner.store.snapshot().ares.auto_restart,
                        sup.inner.store.snapshot().ares.max_restarts,
                    )
                };
                let error = if success {
                    None
                } else {
                    Some(format!(
                        "Ares exited with {}{}",
                        code.map(|c| c.to_string())
                            .unwrap_or_else(|| "a signal".into()),
                        if stopping { " (stop requested)" } else { "" }
                    ))
                };
                let ran_secs = started_at.map_or(0, |at| now_secs().saturating_sub(at));
                // A stop Easy-Ares asked for is not a crash of the build.
                if sup.inner.builds.run_ended(stopping) {
                    sup.inner
                        .events
                        .send("builds", serde_json::json!({ "changed": true }));
                }
                let mut crashes = 0;
                sup.set_state(|state| {
                    state.pid = None;
                    state.last_exit = code;
                    state.status = if stopping { "stopped" } else { "failed" }.into();
                    state.last_error = error.clone();
                    if !stopping && desired {
                        state.restarts = crashes_after_exit(state.restarts, ran_secs, was_running);
                    }
                    crashes = state.restarts;
                });
                sup.append_log(
                    "easy-ares",
                    error.clone().unwrap_or_else(|| "Ares stopped".into()),
                );
                if desired && !stopping && auto_restart && crashes <= max_restarts {
                    let delay = Duration::from_secs(1u64 << crashes.saturating_sub(1).min(5));
                    tokio::time::sleep(delay).await;
                    // Auto-restart is driven by the supervisor's watchdog task,
                    // not by this monitor: the monitor has already moved the
                    // child and must stay Send.
                    let _ = sup.inner.restart_tx.send(()).await;
                }
            });
        }

        let client = AresClient::from_settings(&data);
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(data.ares.startup_timeout_seconds.max(5));
        loop {
            if self.state().pid.is_none() {
                let error = self
                    .state()
                    .last_error
                    .unwrap_or_else(|| "Ares exited".into());
                self.set_state(|state| {
                    state.desired = false;
                    state.status = "failed".into();
                    state.last_error = Some(error.clone());
                });
                anyhow::bail!("{error}");
            }
            if client.health().await {
                self.set_state(|state| {
                    state.status = "running".into();
                    state.last_error = None;
                });
                self.append_log("easy-ares", "Ares is healthy".into());
                if data.ares.preload_active
                    && let Some(active) = data.active.clone()
                {
                    let client = client.clone();
                    tokio::spawn(async move {
                        let _ = client.load(&active).await;
                    });
                }
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                // Wait for the unhealthy child to exit. Returning while its
                // pid is still recorded would make a following start (for
                // example an apply rollback) believe Ares is already running.
                if let Err(error) = self.stop_locked().await {
                    self.append_log("easy-ares", format!("stopping unhealthy Ares: {error}"));
                }
                self.set_state(|state| {
                    state.desired = false;
                    state.status = "failed".into();
                    state.last_error =
                        Some("Ares did not become healthy before the startup timeout".into());
                });
                anyhow::bail!("Ares did not answer /health before the startup timeout");
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn start_if_desired(&self) -> Result<()> {
        let _guard = self.inner.op.lock().await;
        let state = self.state();
        if !state.desired || state.pid.is_some() {
            return Ok(());
        }
        self.start_locked().await
    }

    async fn stop_locked(&self) -> Result<()> {
        let pid = self.state().pid;
        self.set_state(|state| {
            state.desired = false;
            state.status = if state.pid.is_some() {
                "stopping"
            } else {
                "stopped"
            }
            .into();
        });
        let Some(pid) = pid else {
            return Ok(());
        };
        let data = self.inner.store.snapshot();
        let grace = Duration::from_secs(data.ares.graceful_stop_seconds.max(1));
        let _ = signal(pid, libc::SIGTERM);
        if wait_exit(self, grace).await {
            self.set_state(|state| {
                state.status = "stopped".into();
            });
            return Ok(());
        }
        self.append_log(
            "easy-ares",
            "Ares did not stop in time; asking again and then killing".into(),
        );
        let _ = signal(pid, libc::SIGTERM);
        if wait_exit(self, Duration::from_secs(10)).await {
            self.set_state(|state| {
                state.status = "stopped".into();
            });
            return Ok(());
        }
        let _ = signal(pid, libc::SIGKILL);
        if wait_exit(self, Duration::from_secs(10)).await {
            self.set_state(|state| {
                state.status = "stopped".into();
            });
            return Ok(());
        }
        anyhow::bail!("could not stop Ares (pid {pid})")
    }

    pub async fn shutdown(&self) {
        let _ = self.stop().await;
    }
}

/// The Ares command with the environment Easy-Ares gives it, its output
/// piped, in a session of its own that dies with Easy-Ares. Used for the
/// supervised Ares and for test runs.
pub(crate) fn ares_command(
    binary: &std::path::Path,
    args: &[String],
    data: &crate::store::FileData,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(binary);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command.env_remove("ARES_LISTEN_FD");
    command.env_remove("ARES_CONFIG");
    command.env_remove("ARES_MODELS_PRESET");
    if !data.ares.log.level.trim().is_empty() {
        command.env("RUST_LOG", data.ares.log.level.trim());
    }
    for (key, value) in &data.ares.env {
        command.env(key, value);
    }
    if !data.ares.working_dir.trim().is_empty() {
        command.current_dir(&data.ares.working_dir);
    }
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            // A new session makes the whole Ares tree one process group,
            // and the parent-death signal keeps it from surviving a
            // crashed Easy-Ares.
            libc::setsid();
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    command
}

/// Hands each line of a child's output to `each` until the output ends.
/// Bytes that are not UTF-8 are replaced, never a reason to stop: a reader
/// that stopped would leave the pipe full, and Ares would hang on its next
/// write. Very long lines are cut to keep the log's memory bounded.
pub(crate) async fn each_line<R>(output: R, mut each: impl FnMut(String))
where
    R: tokio::io::AsyncRead + Unpin,
{
    const LONGEST: usize = 64 * 1024;
    let mut reader = BufReader::new(output);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) => break,
            Ok(_) => {
                while matches!(buffer.last(), Some(b'\n' | b'\r')) {
                    buffer.pop();
                }
                buffer.truncate(LONGEST);
                each(String::from_utf8_lossy(&buffer).into_owned());
            }
            // A read error on a pipe means the child is gone.
            Err(_) => break,
        }
    }
}

async fn wait_exit(sup: &Supervisor, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if sup.state().pid.is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    sup.state().pid.is_none()
}

pub(crate) fn signal(pid: u32, sig: i32) -> std::io::Result<()> {
    let result = unsafe { libc::kill(-(pid as i32), sig) };
    if result == 0 {
        return Ok(());
    }
    let result = unsafe { libc::kill(pid as i32, sig) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// A run that stayed up this long counts as recovered: its crash starts the
/// count, and the back-off, again from one.
const STABLE_RUN_SECS: u64 = 300;

/// How long `ares --check-preset` may run before the apply goes on without
/// it. It reads each model file's metadata, about a second for a 30B model.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// The longest a restart waits for a stopped Ares to free the GPU.
const RELEASE_WAIT: Duration = Duration::from_secs(60);

/// The number of unexpected exits in a row after one more, given how long the
/// run that just ended lasted and whether it had become healthy.
fn crashes_after_exit(previous: u32, ran_secs: u64, was_running: bool) -> u32 {
    if was_running && ran_secs >= STABLE_RUN_SECS {
        1
    } else {
        previous.saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn output_that_is_not_utf8_is_read_to_the_end() {
        // An invalid byte once ended the reader; the pipe then filled and
        // Ares hung on its next write.
        let mut output = b"first\r\nbad \xff\xfe byte\n".to_vec();
        output.extend(std::iter::repeat_n(b'x', 100_000));
        output.extend(b"\nlast without newline");
        let mut lines = Vec::new();
        each_line(&output[..], |line| lines.push(line)).await;
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "bad \u{fffd}\u{fffd} byte");
        assert_eq!(lines[2].len(), 64 * 1024);
        assert_eq!(lines[3], "last without newline");
    }

    #[test]
    fn a_stable_run_starts_the_crash_count_again() {
        // Crashes during or soon after a start add up.
        assert_eq!(crashes_after_exit(0, 3, false), 1);
        assert_eq!(crashes_after_exit(4, 20, true), 5);
        assert_eq!(crashes_after_exit(9, STABLE_RUN_SECS, false), 10);
        // A healthy run of five minutes or more counts as recovered.
        assert_eq!(crashes_after_exit(9, STABLE_RUN_SECS, true), 1);
        assert_eq!(crashes_after_exit(u32::MAX, 10, true), u32::MAX);
    }
}
