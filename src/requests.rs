//! Recent requests, from the lines Ares logs for each one: counts and
//! timings only. These lines carry no prompt or reply text (Ares logs text
//! only with `--log-text`, which Easy-Ares leaves off).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;

/// Requests kept, newest last.
const KEPT: usize = 100;
/// A request with no line for this long is no longer counted as open.
const STALE_SECS: u64 = 3600;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Request {
    pub id: String,
    pub model: String,
    /// chat, completion, …: Ares' own word.
    pub kind: String,
    /// waiting (taken, not started), running, or done.
    pub status: String,
    pub taken_at: u64,
    pub finished_at: Option<u64>,
    /// How long it waited for a sequence.
    pub waited_ms: Option<f64>,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    /// Time to read the part of the prompt that was not cached.
    pub prompt_ms: Option<f64>,
    pub generated: Option<u64>,
    pub thinking: Option<u64>,
    pub decode_tps: Option<f64>,
    pub drafts_accepted: Option<f64>,
    /// stop, length, cancelled, …
    pub finish: Option<String>,
    #[serde(skip)]
    last_seen: u64,
}

impl Request {
    /// From the request reaching Ares to its first token, when known.
    pub fn first_token_ms(&self) -> Option<f64> {
        Some(self.waited_ms? + self.prompt_ms.unwrap_or(0.0))
    }
}

#[derive(Debug, Default)]
pub struct Requests {
    list: Mutex<VecDeque<Request>>,
}

/// What the Overview shows: the newest requests first and what is open.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub waiting: usize,
    pub running: usize,
    pub recent: Vec<RecentRequest>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecentRequest {
    #[serde(flatten)]
    pub request: Request,
    pub first_token_ms: Option<f64>,
}

impl Requests {
    /// Follows Ares' log for the life of the process.
    pub fn spawn(
        mut logs: tokio::sync::broadcast::Receiver<crate::supervisor::LogLine>,
    ) -> Arc<Self> {
        let requests = Arc::new(Self::default());
        let watching = requests.clone();
        tokio::spawn(async move {
            loop {
                match logs.recv().await {
                    Ok(entry) if entry.stream != "easy-ares" => {
                        watching.observe(&entry.line, entry.at);
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        });
        requests
    }

    /// Reads one log line, json or text, logged at `at` (seconds).
    pub fn observe(&self, line: &str, at: u64) {
        if !line.contains("request ") {
            return;
        }
        let message = if line.trim_start().starts_with('{') {
            match serde_json::from_str::<Value>(line) {
                Ok(v) => v
                    .pointer("/fields/message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                Err(_) => return,
            }
        } else {
            line.to_owned()
        };
        let Some(rest) = message.trim_start().strip_prefix("request ") else {
            return;
        };
        let Some((id, what)) = rest.split_once(' ') else {
            return;
        };
        let what = what.trim_start();
        let mut list = self.list.lock().unwrap();
        if let Some(taken) = what.strip_prefix("taken: ") {
            let mut parts = taken.split(", ");
            let kind = parts.next().unwrap_or_default().to_owned();
            let model = parts
                .find_map(|p| p.strip_prefix("model "))
                .unwrap_or_default()
                .to_owned();
            list.push_back(Request {
                id: id.to_owned(),
                model,
                kind,
                status: "waiting".into(),
                taken_at: at,
                last_seen: at,
                ..Request::default()
            });
            while list.len() > KEPT {
                list.pop_front();
            }
            return;
        }
        let Some(request) = list.iter_mut().rev().find(|r| r.id == id) else {
            return;
        };
        request.last_seen = at;
        if let Some(started) = what.strip_prefix("started after ") {
            request.status = "running".into();
            request.waited_ms = started.split(':').next().and_then(duration_ms);
            request.prompt_tokens = number_after(started, "prompt of ").map(|n| n as u64);
            request.cached_tokens = number_before(started, " from the cache").map(|n| n as u64);
        } else if let Some(eval) = what.strip_prefix("prompt eval time =") {
            request.prompt_ms = number_before(eval, " ms");
        } else if let Some(eval) = what.strip_prefix("eval time =") {
            request.decode_tps = number_before(eval, " tokens per second");
        } else if let Some(drafts) = what.strip_prefix("draft acceptance =") {
            request.drafts_accepted = drafts
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok());
        } else if let Some(finished) = what.strip_prefix("finished (") {
            request.status = "done".into();
            request.finished_at = Some(at);
            request.finish = finished.split(')').next().map(str::to_owned);
            request.prompt_tokens = number_after(finished, "prompt of ")
                .map(|n| n as u64)
                .or(request.prompt_tokens);
            request.cached_tokens = number_before(finished, " from the cache")
                .map(|n| n as u64)
                .or(request.cached_tokens);
            request.generated = number_before(finished, " generated").map(|n| n as u64);
            request.thinking = number_before(finished, " of them thinking").map(|n| n as u64);
        }
    }

    /// The newest `count` requests first, and how many wait and run now.
    pub fn summary(&self, count: usize, now: u64) -> Summary {
        let list = self.list.lock().unwrap();
        let open = |status: &str| {
            list.iter()
                .filter(|r| r.status == status && now.saturating_sub(r.last_seen) < STALE_SECS)
                .count()
        };
        Summary {
            waiting: open("waiting"),
            running: open("running"),
            recent: list
                .iter()
                .rev()
                .take(count)
                .map(|r| RecentRequest {
                    first_token_ms: r.first_token_ms(),
                    request: r.clone(),
                })
                .collect(),
        }
    }
}

/// "1.1 ms", "122 us", "2.5 s": a duration as Ares writes it, in ms.
fn duration_ms(text: &str) -> Option<f64> {
    let mut parts = text.split_whitespace();
    let value: f64 = parts.next()?.parse().ok()?;
    let scale = match parts.next()? {
        "ns" => 1e-6,
        "us" | "µs" => 1e-3,
        "ms" => 1.0,
        "s" => 1e3,
        _ => return None,
    };
    Some(value * scale)
}

/// The number that ends right before `suffix` (its first occurrence).
fn number_before(text: &str, suffix: &str) -> Option<f64> {
    let end = text.find(suffix)?;
    let head = &text[..end];
    let start = head
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map_or(0, |i| i + 1);
    head[start..].parse().ok()
}

/// The number that starts right after `prefix`.
fn number_after(text: &str, prefix: &str) -> Option<f64> {
    let (_, rest) = text.split_once(prefix)?;
    rest.chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<String>()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(message: &str) -> String {
        serde_json::json!({ "level": "INFO", "fields": { "message": message } }).to_string()
    }

    #[test]
    fn a_request_is_followed_from_taken_to_finished() {
        // Ares 192928b's own lines (2026-12-02).
        let requests = Requests::default();
        let r = "request 18ed8d947111fedc";
        requests.observe(&line(&format!("{r} taken: chat, model qwen38-27b, streamed, max_tokens 26331, temperature 1, top_k 20, top_p 0.95, min_p 0, tools 12, a grammar or schema")), 100);
        let s = requests.summary(10, 100);
        assert_eq!((s.waiting, s.running), (1, 0));
        requests.observe(&line(&format!("{r} started after 5.4 ms: prompt of 34971 tokens, 33464 from the cache, 1507 to compute")), 100);
        requests.observe(&line(&format!("{r} prompt eval time =    1715.93 ms /  1507 tokens (    1.14 ms per token,   878.24 tokens per second)")), 102);
        assert_eq!(requests.summary(10, 102).running, 1);
        requests.observe(&line(&format!("{r}        eval time =      80.60 ms /     8 tokens (   11.51 ms per token,    86.85 tokens per second)")), 110);
        requests.observe(&line(&format!("{r} draft acceptance = 0.54889 (  320 accepted /   583 proposed), mean len =  3.25, mean chain =  4.11")), 110);
        requests.observe(&line(&format!("{r} finished (stop): prompt of 34971 tokens (33464 from the cache), 716 generated (519 of them thinking)")), 110);
        // Another request's lines are not mixed in.
        requests.observe(
            &line("request ffff prompt eval time = 1.0 ms / 1 tokens"),
            111,
        );
        let s = requests.summary(10, 111);
        assert_eq!((s.waiting, s.running), (0, 0));
        let done = &s.recent[0].request;
        assert_eq!(done.model, "qwen38-27b");
        assert_eq!(done.kind, "chat");
        assert_eq!(done.status, "done");
        assert_eq!(done.prompt_tokens, Some(34_971));
        assert_eq!(done.cached_tokens, Some(33_464));
        assert_eq!(done.generated, Some(716));
        assert_eq!(done.thinking, Some(519));
        assert_eq!(done.finish.as_deref(), Some("stop"));
        assert_eq!(done.decode_tps, Some(86.85));
        assert_eq!(done.drafts_accepted, Some(0.54889));
        assert!((s.recent[0].first_token_ms.unwrap() - 1721.33).abs() < 0.01);
        // Ares writes short waits in microseconds.
        requests.observe(&line("request bbbb taken: chat, model x"), 150);
        requests.observe(&line("request bbbb started after 122 us: prompt of 20 tokens, 3 from the cache, 17 to compute"), 150);
        requests.observe(
            &line("request bbbb prompt eval time =     166.53 ms /    20 tokens"),
            150,
        );
        let quick = requests.summary(1, 150);
        assert!((quick.recent[0].first_token_ms.unwrap() - 166.652).abs() < 0.001);
        assert_eq!(duration_ms("2.5 s"), Some(2500.0));
        // A request that never finishes stops counting as open after an hour.
        requests.observe(&line("request aaaa taken: chat, model x"), 200);
        assert_eq!(requests.summary(10, 200).waiting, 1);
        assert_eq!(requests.summary(10, 150 + STALE_SECS).running, 0);
        assert_eq!(requests.summary(10, 200 + STALE_SECS).waiting, 0);
    }
}
