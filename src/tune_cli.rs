//! `easy-ares tune`: finds the best settings for a configuration from the
//! command line, through the running Easy-Ares (the same job as Find the best
//! settings in the dashboard).

use std::collections::BTreeSet;
use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::mcp::{AdminClient, Target};

#[derive(Debug, Clone)]
pub struct TuneArgs {
    pub config: String,
    /// balanced, context or speed.
    pub goal: String,
    pub loads: Option<u64>,
    pub repeats: Option<u64>,
    /// Make the winner a new configuration when the job is done.
    pub create: bool,
    /// Per cent of the context the new configuration leaves free.
    pub margin: Option<f64>,
    /// Do not ask before stopping Ares.
    pub yes: bool,
}

pub async fn run(target: Target, args: TuneArgs) -> Result<()> {
    if !matches!(args.goal.as_str(), "balanced" | "context" | "speed") {
        return Err(anyhow!("--goal must be balanced, context or speed"));
    }
    if !args.yes && !confirm(&args.config)? {
        println!("Nothing started.");
        return Ok(());
    }
    let client = AdminClient::new(target);
    let mut body = json!({
        "base_config_id": args.config,
        "search": true,
        "objective": args.goal,
        "allow_downtime": true,
    });
    if let Some(loads) = args.loads {
        body["max_loads"] = json!(loads);
    }
    if let Some(repeats) = args.repeats {
        body["repeats"] = json!(repeats);
    }
    let started = client
        .post("/tuning/jobs", body)
        .await
        .map_err(|e| anyhow!(e))?;
    let id = started
        .get("job_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Easy-Ares did not return a job id: {started}"))?
        .to_owned();
    println!(
        "Tuning {} ({}), job {id}. Ctrl+C cancels and puts Ares back.",
        args.config, args.goal
    );

    let mut shown = BTreeSet::new();
    let mut stage = String::new();
    let path = format!("/tuning/jobs/{id}");
    let job = loop {
        let job = tokio::select! {
            job = client.get(&path) => job.map_err(|e| anyhow!(e))?,
            _ = tokio::signal::ctrl_c() => {
                println!("\nCancelling…");
                client
                    .post(&format!("/tuning/jobs/{id}/cancel"), json!({}))
                    .await
                    .map_err(|e| anyhow!(e))?;
                continue;
            }
        };
        let now = job.get("stage").and_then(Value::as_str).unwrap_or_default();
        if now != stage && !now.is_empty() {
            stage = now.to_owned();
        }
        for candidate in job
            .get("candidates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let n = candidate.get("n").and_then(Value::as_u64).unwrap_or(0);
            let status = candidate
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(
                status,
                "done" | "failed" | "cancelled" | "stopped" | "skipped"
            ) && shown.insert(n)
            {
                println!("{}", candidate_line(candidate));
            }
        }
        if job.get("status").and_then(Value::as_str) != Some("running") {
            break job;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };

    let text = |key: &str| job.get(key).and_then(Value::as_str).unwrap_or_default();
    println!();
    println!("Job {}: {}", id, text("status"));
    if !text("verdict").is_empty() {
        println!("Best: {}", text("verdict"));
    }
    for suggestion in job
        .get("suggestions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        println!("Your choice: {suggestion}");
    }
    if !text("restore").is_empty() {
        println!("{}", text("restore"));
    }
    if !text("error").is_empty() {
        println!("Error: {}", text("error"));
    }
    if args.create && job.get("winner").is_some_and(|w| !w.is_null()) {
        let mut body = json!({});
        if let Some(margin) = args.margin {
            body["context_margin"] = json!(margin);
        }
        let config = client
            .post(&format!("/tuning/jobs/{id}/configs"), body)
            .await
            .map_err(|e| anyhow!(e))?;
        if let Some(margin) = config
            .pointer("/tuned/context_margin")
            .and_then(Value::as_f64)
        {
            println!(
                "{margin} % of the context is left free, so it still loads, and keeps its drafter, when other programs take more VRAM (--margin 0 for none)."
            );
        }
        println!(
            "Made the configuration '{}'. It is not applied or a favorite: apply it in the dashboard, or with the MCP apply tool.",
            config.get("id").and_then(Value::as_str).unwrap_or("?")
        );
    } else if job.get("winner").is_some_and(|w| !w.is_null()) {
        println!(
            "Make it a configuration with --create, or under Test loads and auto-tune in the dashboard."
        );
    }
    Ok(())
}

fn confirm(config: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Err(anyhow!(
            "tuning stops Ares while it runs; pass --yes to start it without a terminal"
        ));
    }
    print!(
        "Tuning '{config}' stops Ares and loads it with other settings, one after another; requests fail until it is put back. Start? [y/N] "
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

/// One finished candidate in a line: what it changed, and what it measured
/// or why it failed.
pub fn candidate_line(c: &Value) -> String {
    let n = c.get("n").and_then(Value::as_u64).unwrap_or(0);
    let options = c.get("options").and_then(Value::as_object);
    let settings = match options {
        Some(map) if !map.is_empty() => map
            .iter()
            .map(|(k, v)| match v {
                Value::Null => format!("no {k}"),
                Value::String(s) => format!("{k} {s}"),
                other => format!("{k} {other}"),
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => "as saved".into(),
    };
    let status = c.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "done" {
        let error = c.get("error").and_then(Value::as_str).unwrap_or("");
        return format!(
            "#{n} {settings}: {status}{}",
            if error.is_empty() {
                String::new()
            } else {
                format!(" — {error}")
            }
        );
    }
    let number = |key: &str| c.get(key).and_then(Value::as_f64);
    let mut parts = Vec::new();
    if let Some(tps) = number("decode_tps") {
        parts.push(format!("writing {tps:.1} tok/s"));
    }
    if let Some(tps) = number("prompt_tps") {
        parts.push(format!("reading {tps:.0} tok/s"));
    }
    if let Some(context) = c
        .pointer("/options/context")
        .and_then(Value::as_u64)
        .or_else(|| c.pointer("/measured/context").and_then(Value::as_u64))
    {
        parts.push(format!("{context} tokens"));
    }
    if c.get("drafter_dropped").and_then(Value::as_bool) == Some(true) {
        parts.push("Ares left the drafter out".into());
    }
    if let Some(load) = number("load_seconds") {
        parts.push(format!("loaded in {load:.0} s"));
    }
    format!("#{n} {settings}: {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_lines_say_what_changed_and_what_was_measured() {
        let done = json!({
            "n": 3, "status": "done", "options": { "ubatch-size": 1024 },
            "decode_tps": 104.1, "prompt_tps": 1500.0, "load_seconds": 21.0,
            "measured": { "context": 90112 }
        });
        assert_eq!(
            candidate_line(&done),
            "#3 ubatch-size 1024: writing 104.1 tok/s, reading 1500 tok/s, 90112 tokens, loaded in 21 s"
        );
        let dropped = json!({
            "n": 2, "status": "done", "options": { "context": 93184 },
            "decode_tps": 44.6, "drafter_dropped": true
        });
        assert_eq!(
            candidate_line(&dropped),
            "#2 context 93184: writing 44.6 tok/s, 93184 tokens, Ares left the drafter out"
        );
        let failed = json!({
            "n": 2, "status": "failed",
            "options": { "drafters": ["none"], "draft-vocab": null },
            "error": "no room"
        });
        assert_eq!(
            candidate_line(&failed),
            "#2 draft-vocab null, drafters [\"none\"]: failed — no room"
                .replace("draft-vocab null", "no draft-vocab")
        );
        assert_eq!(
            candidate_line(&json!({ "n": 1, "status": "done", "options": {} })),
            "#1 as saved: "
        );
    }
}
