use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::store::FileData;

/// The Ares main commit this build was developed and tested against.
pub const TESTED_ARES_COMMIT: &str = "0a8ffef5ddc7a62fef52bd97e0b83668f7b2d6bd";

#[derive(Clone)]
pub struct AresClient {
    pub http: reqwest::Client,
    pub base: String,
    pub api_key: Option<String>,
}

impl AresClient {
    pub fn from_settings(data: &FileData) -> Self {
        let base = format!("http://{}", data.ares.internal_listen.trim());
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            base,
            api_key: (!data.server.api_key.trim().is_empty())
                .then(|| data.server.api_key.trim().to_owned()),
        }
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

/// Run `<binary> --version` and return what it says.
pub async fn validate_binary(binary: &str, working_dir: &str) -> Result<VersionInfo> {
    let resolved = crate::util::which(binary)
        .ok_or_else(|| anyhow::anyhow!("binary not found or not executable: {binary}"))?;
    let mut command = tokio::process::Command::new(&resolved);
    command.arg("--version").stdin(std::process::Stdio::null());
    if !working_dir.trim().is_empty() {
        command.current_dir(working_dir);
    }
    let output = tokio::time::timeout(Duration::from_secs(8), command.output())
        .await
        .context("timed out running ares --version")?
        .context("running ares --version")?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        anyhow::bail!("ares --version exited with {}: {err}", output.status);
    }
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

pub fn detect_binaries(data: &FileData) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(path) = crate::util::which(&data.ares.binary) {
        candidates.push(path.to_string_lossy().into_owned());
    }
    for dir in std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
    {
        let candidate = dir.join("ares");
        if crate::util::is_executable(&candidate) {
            candidates.push(candidate.to_string_lossy().into_owned());
        }
    }
    for path in [
        "/usr/local/bin/ares",
        "/usr/bin/ares",
        "/opt/ares/ares",
        "/opt/ares/bin/ares",
    ] {
        if crate::util::is_executable(std::path::Path::new(path)) {
            candidates.push(path.to_owned());
        }
    }
    let mut roots = vec![crate::util::home_dir().join("ares")];
    if !data.ares.working_dir.trim().is_empty() {
        roots.push(std::path::PathBuf::from(&data.ares.working_dir));
    }
    for root in roots {
        for rel in ["target/release/ares", "target/debug/ares"] {
            let candidate = root.join(rel);
            if crate::util::is_executable(&candidate) {
                candidates.push(candidate.to_string_lossy().into_owned());
            }
        }
    }
    candidates.sort();
    candidates.dedup();
    candidates
}
