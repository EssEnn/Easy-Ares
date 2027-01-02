use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::store::FileData;

/// The Ares commit (v0.1.2) this build was developed and tested against.
pub const TESTED_ARES_COMMIT: &str = "a202083df22cebb7c5c62caacc25144a97d6c19e";

#[derive(Clone)]
pub struct AresClient {
    pub http: reqwest::Client,
    pub base: String,
    pub api_key: Option<String>,
    /// The log of this Ares' requests, told of the token counts this client
    /// asks for (`Requests::count_call`).
    pub requests: Option<std::sync::Arc<crate::requests::Requests>>,
}

impl AresClient {
    /// A client of the Ares Settings describe. The one that runs may have been
    /// started before they changed: `Supervisor::client` talks to that.
    pub fn from_settings(data: &FileData) -> Self {
        // Ares takes any of the keys of Settings, which may be several
        // separated by commas; one is enough for Easy-Ares' requests.
        let key = crate::preset::api_keys(data).into_iter().next();
        Self::new(&data.ares.internal_listen, key)
    }

    pub fn new(listen: &str, api_key: Option<String>) -> Self {
        let base = format!("http://{}", listen.trim());
        crate::util::install_tls_provider();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            base,
            api_key,
            requests: None,
        }
    }

    /// The same client, telling `requests` of the token counts it asks for.
    pub fn with_requests(mut self, requests: std::sync::Arc<crate::requests::Requests>) -> Self {
        self.requests = Some(requests);
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.get(format!("{}{}", self.base, path));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        req
    }

    pub fn post(&self, path: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.post(format!("{}{}", self.base, path));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        req
    }

    pub async fn health(&self) -> bool {
        self.get("/health")
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    pub async fn models(&self) -> Result<Value> {
        let response = self
            .get("/v1/models")
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("calling Ares /v1/models")?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            anyhow::bail!("Ares /v1/models returned {status}: {text}");
        }
        serde_json::from_str(&text).context("reading Ares /v1/models")
    }

    pub async fn metrics(&self, model: Option<&str>) -> Result<String> {
        let path = match model {
            Some(model) => format!("/metrics?model={}", url_encode(model)),
            None => "/metrics".to_owned(),
        };
        let response = self
            .get(&path)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .with_context(|| format!("calling Ares {path}"))?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            anyhow::bail!("Ares {path} returned {status}: {text}");
        }
        Ok(text)
    }

    pub async fn props(&self, model: Option<&str>) -> Result<Value> {
        let path = match model {
            Some(model) => format!("/props?model={}", url_encode(model)),
            None => "/props".to_owned(),
        };
        let response = self
            .get(&path)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("calling Ares /props")?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            anyhow::bail!("Ares /props returned {status}: {text}");
        }
        serde_json::from_str(&text).context("reading Ares /props")
    }

    /// What Ares does with `model` now (`loading`, `loaded`, `failed`,
    /// `unloaded`), and why it failed. None while Ares does not answer or
    /// does not know the model.
    pub async fn model_status(&self, model: &str) -> Option<(String, Option<String>)> {
        let models = self.models().await.ok()?;
        let entry = models
            .get("data")?
            .as_array()?
            .iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some(model))?;
        let status = entry.get("status")?;
        Some((
            status.get("value")?.as_str()?.to_owned(),
            status
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ))
    }

    /// Asks for `model` to be loaded. Ares answers once it has begun, not
    /// once the model is there: `model_status` says how it went.
    pub async fn load(&self, model: &str) -> Result<()> {
        let response = self
            .post("/models/load")
            .json(&serde_json::json!({ "model": model }))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("calling Ares /models/load")?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("Ares /models/load returned {status}: {text}");
        }
        Ok(())
    }

    /// One fixed generation for measuring speed: the chat `messages`, the
    /// `sampling` fields (`{"temperature": 0}` for greedy, `{}` for the
    /// configuration's own), a reply of exactly `max_tokens` (`ignore_eos`).
    /// `cache_prompt` decides whether the prompt may start from, and is kept
    /// in, the prompt cache. Returns Ares' reply, whose `timings` hold the
    /// token counts and rates.
    pub async fn benchmark(
        &self,
        model: &str,
        messages: &Value,
        max_tokens: u32,
        cache_prompt: bool,
        sampling: &Value,
    ) -> Result<Value> {
        let mut body = serde_json::json!({
            "model": model,
            "messages": messages,
            "max_tokens": max_tokens,
            "ignore_eos": true,
            "cache_prompt": cache_prompt,
        });
        merge(&mut body, sampling);
        self.chat(&body).await
    }

    /// A reply for measuring speed that ends where the model ends it, or at
    /// `max_tokens`: unlike [`AresClient::benchmark`], no `ignore_eos`, so a
    /// reply is never forced past its end, where a model tends to repeat
    /// itself and a drafter guesses unusually well. Ask for something longer
    /// than `max_tokens` to time a full reply.
    pub async fn reply(
        &self,
        model: &str,
        messages: &Value,
        max_tokens: u32,
        cache_prompt: bool,
        sampling: &Value,
    ) -> Result<Value> {
        let mut body = serde_json::json!({
            "model": model,
            "messages": messages,
            "max_tokens": max_tokens,
            "cache_prompt": cache_prompt,
        });
        merge(&mut body, sampling);
        self.chat(&body).await
    }

    /// A non-streaming chat completion with `body` as given (model,
    /// messages, sampling, `max_tokens`). Returns Ares' reply.
    pub async fn chat(&self, body: &Value) -> Result<Value> {
        let mut body = body.clone();
        merge(&mut body, &serde_json::json!({ "stream": false }));
        let response = self
            .post("/v1/chat/completions")
            .json(&body)
            .timeout(Duration::from_secs(3600))
            .send()
            .await
            .context("calling Ares /v1/chat/completions")?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            anyhow::bail!("Ares /v1/chat/completions returned {status}: {text}");
        }
        serde_json::from_str(&text).context("reading the Ares reply")
    }

    /// How many tokens a one-message chat prompt is for `model`, with its
    /// chat template (Ares' `/tokenize` with `messages`).
    pub async fn count_prompt_tokens(&self, model: &str, prompt: &str) -> Result<u64> {
        let _call = self.requests.as_ref().map(|r| r.count_call());
        let response = self
            .post("/tokenize")
            .json(&serde_json::json!({
                "model": model,
                "messages": [{ "role": "user", "content": prompt }],
            }))
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .context("calling Ares /tokenize")?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            anyhow::bail!("Ares /tokenize returned {status}: {text}");
        }
        let value: Value = serde_json::from_str(&text).context("reading Ares /tokenize")?;
        value
            .get("tokens")
            .and_then(Value::as_array)
            .map(|t| t.len() as u64)
            .context("Ares /tokenize answered without tokens")
    }

    /// A client for an Ares on another address, such as a test run.
    pub fn at(&self, address: &str) -> Self {
        Self {
            http: self.http.clone(),
            base: format!("http://{address}"),
            api_key: self.api_key.clone(),
            requests: None,
        }
    }

    pub async fn unload(&self, model: &str) -> Result<()> {
        let response = self
            .post("/models/unload")
            .json(&serde_json::json!({ "model": model }))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("calling Ares /models/unload")?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("Ares /models/unload returned {status}: {text}");
        }
        Ok(())
    }
}

pub fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionInfo {
    pub path: String,
    pub version: String,
    pub raw: String,
}

use serde::Serialize;

/// How long `ares --version`, `--help` and `--help-json` may run before the child is
/// killed.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Run `<binary> <arg>` with stdin closed and a deadline. The child is killed
/// when the deadline passes: a binary that ignores the argument and starts
/// serving must not keep running, or keep a blocking thread, in the
/// background.
async fn probe(
    binary: &str,
    working_dir: &str,
    arg: &str,
    timeout: Duration,
) -> Result<(std::path::PathBuf, std::process::Output)> {
    let resolved = crate::util::which(binary)
        .ok_or_else(|| anyhow::anyhow!("binary not found or not executable: {binary}"))?;
    let mut command = tokio::process::Command::new(&resolved);
    command
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    if !working_dir.trim().is_empty() {
        command.current_dir(working_dir);
    }
    // A program just written is "busy" while a child another thread forked
    // meanwhile still holds the file open for writing, until that child runs
    // its own program: milliseconds.
    let run = async {
        loop {
            match command.output().await {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                result => return result,
            }
        }
    };
    let output = match tokio::time::timeout(timeout, run).await {
        Ok(result) => result.with_context(|| format!("running {} {arg}", resolved.display()))?,
        Err(_) => anyhow::bail!(
            "{} {arg} did not finish within {} s and was stopped; is this an Ares binary?",
            resolved.display(),
            timeout.as_secs_f32()
        ),
    };
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        anyhow::bail!(
            "{} {arg} exited with {}: {err}",
            resolved.display(),
            output.status
        );
    }
    Ok((resolved, output))
}

/// Run `<binary> --version` and return what it says.
pub async fn validate_binary(binary: &str, working_dir: &str) -> Result<VersionInfo> {
    let (resolved, output) = probe(binary, working_dir, "--version", PROBE_TIMEOUT).await?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let version = raw
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| raw.split_whitespace().next().unwrap_or("unknown"))
        .to_owned();
    Ok(VersionInfo {
        path: resolved.to_string_lossy().into_owned(),
        version,
        raw,
    })
}

/// Run `<binary> --help` and return its text.
pub async fn help_text(binary: &str, working_dir: &str, timeout: Duration) -> Result<String> {
    let (_, output) = probe(binary, working_dir, "--help", timeout).await?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run `<binary> --help-json` (Ares `9ff45848` and later) and return its
/// text. An older build exits with "unknown option": an error here.
pub async fn help_json(binary: &str, working_dir: &str, timeout: Duration) -> Result<String> {
    let (_, output) = probe(binary, working_dir, "--help-json", timeout).await?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Copies the fields of `extra` (an object) into `body`.
fn merge(body: &mut Value, extra: &Value) {
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            body.insert(key.clone(), value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn a_program_still_held_open_for_writing_is_run_once_it_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("ares");
        std::fs::write(&program, "#!/bin/sh\necho ares 1.0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let held = std::fs::OpenOptions::new()
            .append(true)
            .open(&program)
            .unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(held);
        });
        let version = validate_binary(&program.to_string_lossy(), "")
            .await
            .unwrap();
        assert_eq!(version.version, "1.0");
    }

    /// A binary that ignores `--help` and keeps running must be killed at the
    /// deadline, not left behind.
    #[tokio::test]
    async fn help_probe_times_out_and_kills_the_child() {
        let dir =
            std::env::temp_dir().join(format!("easy-ares-probe-{}", crate::util::random_token()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        let script = dir.join("hang");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let started = std::time::Instant::now();
        let error = help_text(&script.to_string_lossy(), "", Duration::from_millis(500))
            .await
            .expect_err("a hanging --help must time out");
        assert!(
            format!("{error:#}").contains("did not finish"),
            "unexpected error: {error:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let proc_dir = std::path::Path::new("/proc").join(pid.trim());
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while proc_dir.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!proc_dir.exists(), "the timed-out child was left running");
        let _ = std::fs::remove_dir_all(dir);
    }
}
