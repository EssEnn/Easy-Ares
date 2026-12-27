//! Recent requests, from the lines Ares logs for each one: counts and
//! timings only. These lines carry no prompt or reply text (Ares logs text
//! only with `--log-text`, which Easy-Ares leaves off).

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

/// Requests kept, newest last.
const KEPT: usize = 100;
/// A request with no line for this long is no longer counted as open.
const STALE_SECS: u64 = 3600;
/// How long after a count-only call is answered its "taken" line may still
/// arrive: Ares writes it before it answers, but the line is read from a
/// pipe.
const COUNT_GRACE: Duration = Duration::from_secs(2);
/// How long after its "taken" line a request may be refused without its id,
/// in seconds: Ares does it as it hands the request to the engine, within
/// milliseconds.
const REFUSAL_GRACE: u64 = 2;
/// Finished requests in a row that must lack a line's figures before the line
/// counts as reworded: Ares may leave one out for a single request.
const MISSED_IN_A_ROW: u32 = 3;
/// Seconds after a request's "finished" line before its figures are judged:
/// Ares logs the timing lines right after it.
const JUDGE_AFTER: u64 = 2;
/// Tokens a request must have written to be due an "eval time" line: fewer
/// may all come from its first step.
const EVAL_TOKENS: u64 = 16;
/// Count-only requests remembered, in case Ares logs more about one.
const COUNTED_KEPT: usize = 64;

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
    /// stop, length, cancelled, …, or the HTTP status and code of a refusal
    /// ("503 model_load_failed").
    pub finish: Option<String>,
    /// Ares' reason for a refusal or a failure.
    pub error: Option<String>,
    #[serde(skip)]
    last_seen: u64,
    /// Whether its "started after" line gave the wait and the prompt.
    #[serde(skip)]
    start_read: bool,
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
    counting: Mutex<Counting>,
    reading: Mutex<Reading>,
}

/// How well Ares' lines were read, for `logwatch`.
#[derive(Debug, Default)]
struct Reading {
    finished: u64,
    refused: u64,
    /// Finished requests not judged yet.
    unjudged: VecDeque<String>,
    /// Per line, the latest finished requests in a row without its figures.
    missed: BTreeMap<&'static str, u32>,
}

impl Reading {
    /// Notes which lines a finished request was due and which gave figures.
    fn judge(&mut self, request: &Request) {
        let answered = matches!(
            request.finish.as_deref(),
            Some("stop" | "length" | "tool_calls")
        );
        let generated = request.generated.unwrap_or(0);
        let computed = request
            .prompt_tokens
            .zip(request.cached_tokens)
            .is_some_and(|(prompt, cached)| prompt > cached);
        // A request cancelled while it waited has only its last line, and
        // any cancelled one lacks the timing lines.
        let ran = answered || generated > 0;
        for (line, due, read) in [
            (
                "finished",
                answered,
                request.generated.is_some() && request.prompt_tokens.is_some(),
            ),
            ("started after", ran, request.start_read),
            (
                "prompt eval time",
                answered && computed,
                request.prompt_ms.is_some(),
            ),
            (
                "eval time",
                answered && generated >= EVAL_TOKENS,
                request.decode_tps.is_some(),
            ),
        ] {
            if read {
                self.missed.remove(line);
            } else if due {
                *self.missed.entry(line).or_default() += 1;
            }
        }
    }
}

/// Ares logs "request … taken" for calls that only count tokens
/// (`/tokenize` with messages, `/v1/messages/count_tokens`, the
/// `input_tokens` routes), then answers them without starting or finishing
/// anything. Left alone, each would wait in the list for an hour. Ares
/// reports no queue to check against and does not admit requests in order,
/// so the calls Easy-Ares makes or passes on are matched to their lines
/// instead: a "taken" line that comes while one is open belongs to it.
/// Newer builds (1c90f89f) say "request … counted" for these calls; that line
/// settles its call, and gives back a request matched to it by mistake.
#[derive(Debug, Default)]
struct Counting {
    next: u64,
    /// Open calls and calls answered less than `COUNT_GRACE` ago whose line
    /// has not come: serial and when the call was answered.
    calls: Vec<(u64, Option<Instant>)>,
    /// Requests matched to a call, newest last. A wrong match (a real
    /// request taken in the same moment) comes back to the list with its
    /// next line.
    counted: VecDeque<Request>,
}

/// One count-only call to Ares, open until dropped.
pub struct CountCall {
    requests: Arc<Requests>,
    serial: u64,
}

impl Drop for CountCall {
    fn drop(&mut self) {
        let mut counting = self.requests.counting.lock().unwrap();
        if let Some(call) = counting.calls.iter_mut().find(|c| c.0 == self.serial) {
            call.1 = Some(Instant::now());
        }
    }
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
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        watching.lines_lost()
                    }
                    Err(_) => break,
                }
            }
        });
        requests
    }

    /// Lines were dropped before they were read: figures missing now say
    /// nothing about the wording, as if the lines had been read.
    fn lines_lost(&self) {
        let mut reading = self.reading.lock().unwrap();
        reading.finished += 1;
        reading.unjudged.clear();
        reading.missed.clear();
    }

    /// Another Ares runs now, perhaps another build with other lines.
    pub fn ares_changed(&self) {
        let mut reading = self.reading.lock().unwrap();
        reading.unjudged.clear();
        reading.missed.clear();
    }

    /// The lines that ended a request, the refusals, and the lines whose
    /// figures the latest finished requests lacked.
    pub fn reading(&self, now: u64) -> (u64, u64, Vec<&'static str>) {
        let list = self.list.lock().unwrap();
        let mut reading = self.reading.lock().unwrap();
        for id in std::mem::take(&mut reading.unjudged) {
            let Some(request) = list.iter().rfind(|r| r.id == id) else {
                continue;
            };
            let finished = request.finished_at.unwrap_or(request.last_seen);
            if now.saturating_sub(finished) < JUDGE_AFTER {
                reading.unjudged.push_back(id);
            } else {
                reading.judge(request);
            }
        }
        let missed = reading
            .missed
            .iter()
            .filter(|(_, count)| **count >= MISSED_IN_A_ROW)
            .map(|(line, _)| *line)
            .collect();
        (reading.finished, reading.refused, missed)
    }

    /// Marks a count-only call to this Ares as open until the guard is
    /// dropped, so that its "taken" line is not listed as a request.
    pub fn count_call(self: &Arc<Self>) -> CountCall {
        let mut counting = self.counting.lock().unwrap();
        counting.next += 1;
        let serial = counting.next;
        counting.calls.push((serial, None));
        CountCall {
            requests: self.clone(),
            serial,
        }
    }

    /// Whether a "taken" line just read belongs to a count-only call: the
    /// oldest open one is matched.
    fn claim_count_call(&self) -> bool {
        let now = Instant::now();
        let mut counting = self.counting.lock().unwrap();
        counting
            .calls
            .retain(|(_, answered)| answered.is_none_or(|t| now.duration_since(t) < COUNT_GRACE));
        if counting.calls.is_empty() {
            return false;
        }
        counting.calls.remove(0);
        true
    }

    /// Reads a "counted" line: the call it settles claims no "taken" line. One
    /// that already did took a real request, which goes back to the list.
    fn counted(&self, list: &mut VecDeque<Request>, at: u64) {
        if self.claim_count_call() {
            return;
        }
        let mut counting = self.counting.lock().unwrap();
        let recent = counting
            .counted
            .back()
            .is_some_and(|r| at.saturating_sub(r.last_seen) <= COUNT_GRACE.as_secs());
        if !recent {
            return;
        }
        if let Some(request) = counting.counted.pop_back() {
            list.push_back(request);
            while list.len() > KEPT {
                list.pop_front();
            }
        }
    }

    /// The request a refusal without an id ends: the newest one of its route
    /// taken just before and not started. Ares names no request when the
    /// engine does not take it (a prompt too long for the context, an empty
    /// one). A bad parameter reads the same but was never taken, so a request
    /// that waits just then can be matched wrongly; its next line corrects it.
    fn just_taken(
        &self,
        list: &mut VecDeque<Request>,
        refusal: &Refusal,
        at: u64,
    ) -> Option<usize> {
        // Other refusals (a model that does not load, a wrong key) come
        // before a request is taken.
        if refusal.status != 400 {
            return None;
        }
        let kind = match refusal.route.as_str() {
            "/v1/chat/completions" => "chat",
            "/v1/completions" => "completions",
            "/v1/messages" => "messages",
            "/v1/responses" => "responses",
            _ => return None,
        };
        let fits = |r: &Request| {
            r.kind == kind
                && r.status == "waiting"
                && at.saturating_sub(r.taken_at) <= REFUSAL_GRACE
        };
        let waiting = list.iter().rposition(fits);
        // Or one just matched to a count-only call by mistake.
        let claimed = {
            let counting = self.counting.lock().unwrap();
            let newest = counting.counted.iter().rfind(|r| fits(r));
            newest.map(|r| (r.id.clone(), r.taken_at))
        };
        match claimed {
            Some((id, at)) if waiting.is_none_or(|i| list[i].taken_at < at) => {
                self.listed(list, &id)
            }
            _ => waiting,
        }
    }

    /// The listed request `id`, or one matched to a count-only call that
    /// Ares logs more about, put back in the list: the match was wrong.
    fn listed(&self, list: &mut VecDeque<Request>, id: &str) -> Option<usize> {
        if let Some(index) = list.iter().rposition(|r| r.id == id) {
            return Some(index);
        }
        let mut counting = self.counting.lock().unwrap();
        let index = counting.counted.iter().position(|r| r.id == id)?;
        let request = counting.counted.remove(index)?;
        list.push_back(request);
        while list.len() > KEPT {
            list.pop_front();
        }
        Some(list.len() - 1)
    }

    /// Reads one log line, json or text, logged at `at` (seconds).
    pub fn observe(&self, line: &str, at: u64) {
        if !line.contains("request ") && !line.contains(" /v1/") {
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
        if let Some(refusal) = Refusal::parse(&message) {
            self.refused(refusal, at);
            return;
        }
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
            let request = Request {
                id: id.to_owned(),
                model,
                kind,
                status: "waiting".into(),
                taken_at: at,
                last_seen: at,
                ..Request::default()
            };
            if self.claim_count_call() {
                let mut counting = self.counting.lock().unwrap();
                counting.counted.push_back(request);
                while counting.counted.len() > COUNTED_KEPT {
                    counting.counted.pop_front();
                }
                return;
            }
            list.push_back(request);
            while list.len() > KEPT {
                list.pop_front();
            }
            return;
        }
        if what.starts_with("counted: ") {
            self.counted(&mut list, at);
            return;
        }
        let Some(index) = self.listed(&mut list, id) else {
            return;
        };
        let request = &mut list[index];
        request.last_seen = at;
        if let Some(started) = what.strip_prefix("started after ") {
            request.status = "running".into();
            // It was not the one a refusal without an id was about.
            request.finish = None;
            request.error = None;
            request.finished_at = None;
            request.waited_ms = started.split(':').next().and_then(duration_ms);
            request.prompt_tokens = number_after(started, "prompt of ").map(|n| n as u64);
            request.cached_tokens = number_before(started, " from the cache").map(|n| n as u64);
            request.start_read = request.waited_ms.is_some() && request.prompt_tokens.is_some();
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
            request.error = None;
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
            let mut reading = self.reading.lock().unwrap();
            reading.finished += 1;
            reading.unjudged.push_back(id.to_owned());
            while reading.unjudged.len() > KEPT {
                reading.unjudged.pop_front();
            }
        }
    }

    /// A request Ares refused or that failed: the one it names, the one just
    /// taken when it names none, or a new entry when it was refused before it
    /// was taken (a model that would not load, a bad request).
    fn refused(&self, refusal: Refusal, at: u64) {
        self.reading.lock().unwrap().refused += 1;
        let mut list = self.list.lock().unwrap();
        let known = match refusal.request.as_deref() {
            Some(id) => self.listed(&mut list, id),
            None => self.just_taken(&mut list, &refusal, at),
        };
        let known = known.map(|index| &mut list[index]);
        let finish = format!("{} {}", refusal.status, refusal.code);
        match known {
            Some(request) => {
                request.status = "failed".into();
                request.finish = Some(finish);
                request.error = Some(refusal.message);
                request.finished_at = Some(at);
                request.last_seen = at;
            }
            None => {
                list.push_back(Request {
                    id: refusal.request.unwrap_or_default(),
                    model: refusal.model.unwrap_or_default(),
                    kind: refusal.route,
                    status: "failed".into(),
                    taken_at: at,
                    finished_at: Some(at),
                    finish: Some(finish),
                    error: Some(refusal.message),
                    last_seen: at,
                    ..Request::default()
                });
                while list.len() > KEPT {
                    list.pop_front();
                }
            }
        }
    }

    /// The requests running now, oldest first, of those taken at or after
    /// `since` (when the Ares running now started: a request an earlier Ares
    /// was running when it stopped never finishes).
    pub fn running(&self, now: u64, since: u64) -> Vec<Request> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                r.status == "running"
                    && r.taken_at >= since
                    && now.saturating_sub(r.last_seen) < STALE_SECS
            })
            .cloned()
            .collect()
    }

    /// The finished requests still listed, oldest first.
    pub fn finished(&self) -> Vec<Request> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.status == "done")
            .cloned()
            .collect()
    }

    /// The newest `count` requests first, and how many wait and run now. One
    /// taken before `since`, when the running Ares started, ended with the
    /// Ares that took it, which logged no end.
    pub fn summary(&self, count: usize, now: u64, since: u64) -> Summary {
        let mut list = self.list.lock().unwrap();
        for request in list.iter_mut() {
            if request.taken_at < since && matches!(request.status.as_str(), "waiting" | "running")
            {
                request.status = "failed".into();
                request.finish = Some("Ares stopped".into());
                request.error = Some("Ares stopped before it finished this request".into());
                request.finished_at = Some(request.last_seen);
            }
        }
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

/// Ares' line for a refused or failed request: "POST /v1/chat/completions:
/// 503 model_load_failed (request ID): the model 'x' could not be loaded: …".
struct Refusal {
    route: String,
    status: u16,
    code: String,
    request: Option<String>,
    model: Option<String>,
    message: String,
}

impl Refusal {
    fn parse(message: &str) -> Option<Self> {
        let (route, rest) = message.split_once(": ")?;
        let (method, path) = route.split_once(' ')?;
        if !matches!(method, "GET" | "POST") || !path.starts_with('/') {
            return None;
        }
        let (head, reason) = rest.split_once(": ")?;
        let mut words = head.splitn(2, ' ');
        let status: u16 = words.next()?.parse().ok()?;
        let tail = words.next()?;
        let (code, request) = match tail.split_once(" (request ") {
            Some((code, id)) => (code, Some(id.trim_end_matches(')').to_owned())),
            None => (tail, None),
        };
        let model = reason
            .split_once("model '")
            .and_then(|(_, rest)| rest.split_once('\''))
            .map(|(model, _)| model.to_owned());
        Some(Self {
            route: path.to_owned(),
            status,
            code: code.to_owned(),
            request,
            model,
            message: reason.to_owned(),
        })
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
        let s = requests.summary(10, 100, 0);
        assert_eq!((s.waiting, s.running), (1, 0));
        requests.observe(&line(&format!("{r} started after 5.4 ms: prompt of 34971 tokens, 33464 from the cache, 1507 to compute")), 100);
        requests.observe(&line(&format!("{r} prompt eval time =    1715.93 ms /  1507 tokens (    1.14 ms per token,   878.24 tokens per second)")), 102);
        assert_eq!(requests.summary(10, 102, 0).running, 1);
        let running = requests.running(102, 0);
        assert_eq!(running.len(), 1);
        // An Ares started after it was taken is not running it.
        assert!(requests.running(102, 101).is_empty());
        assert_eq!(
            (running[0].model.as_str(), running[0].prompt_tokens),
            ("qwen38-27b", Some(34_971))
        );
        // Nor does its list show it running for ever.
        let other = Requests::default();
        other.observe(&line("request aa taken: chat, model m"), 100);
        let ended = other.summary(10, 102, 101);
        assert_eq!((ended.waiting, ended.running), (0, 0));
        assert_eq!(ended.recent[0].request.status, "failed");
        requests.observe(&line(&format!("{r}        eval time =      80.60 ms /     8 tokens (   11.51 ms per token,    86.85 tokens per second)")), 110);
        requests.observe(&line(&format!("{r} draft acceptance = 0.54889 (  320 accepted /   583 proposed), mean len =  3.25, mean chain =  4.11")), 110);
        requests.observe(&line(&format!("{r} finished (stop): prompt of 34971 tokens (33464 from the cache), 716 generated (519 of them thinking)")), 110);
        // Another request's lines are not mixed in.
        requests.observe(
            &line("request ffff prompt eval time = 1.0 ms / 1 tokens"),
            111,
        );
        let s = requests.summary(10, 111, 0);
        assert_eq!((s.waiting, s.running), (0, 0));
        assert!(requests.running(111, 0).is_empty());
        assert_eq!(requests.finished()[0].generated, Some(716));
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
        let quick = requests.summary(1, 150, 0);
        assert!((quick.recent[0].first_token_ms.unwrap() - 166.652).abs() < 0.001);
        assert_eq!(duration_ms("2.5 s"), Some(2500.0));
        // A refusal before the request had an id is listed as failed, with
        // Ares' reason (Ares 192928b, 2026-12-03).
        requests.observe(&line("POST /v1/chat/completions: 503 model_load_failed: the model 'qwen38-27b' could not be loaded: --context 90112: the devices hold about 0 tokens of context"), 160);
        let refused = &requests.summary(1, 160, 0).recent[0].request;
        assert_eq!(refused.status, "failed");
        assert_eq!(refused.model, "qwen38-27b");
        assert_eq!(refused.finish.as_deref(), Some("503 model_load_failed"));
        assert!(
            refused
                .error
                .as_deref()
                .unwrap()
                .contains("hold about 0 tokens")
        );
        // One that names its request marks that request failed.
        requests.observe(&line("request cccc taken: chat, model x"), 170);
        requests.observe(
            &line("POST /v1/chat/completions: 500 internal (request cccc): the engine failed"),
            171,
        );
        let failed = &requests.summary(1, 171, 0).recent[0].request;
        assert_eq!(
            (failed.id.as_str(), failed.status.as_str()),
            ("cccc", "failed")
        );
        assert_eq!(failed.error.as_deref(), Some("the engine failed"));
        // A request that never finishes stops counting as open after an hour.
        requests.observe(&line("request aaaa taken: chat, model x"), 200);
        assert_eq!(requests.summary(10, 200, 0).waiting, 1);
        assert_eq!(requests.summary(10, 150 + STALE_SECS, 0).running, 0);
        assert_eq!(requests.summary(10, 200 + STALE_SECS, 0).waiting, 0);
    }

    const TOO_LONG: &str = "400 context_length_exceeded: the prompt has 20053 tokens but the model's context holds 16384: shorten the conversation or the prompt";

    #[test]
    fn a_refusal_without_an_id_ends_the_request_just_taken() {
        // Ares 1c90f89f's own lines (2026-12-27).
        for (kind, route) in [
            ("chat", "/v1/chat/completions"),
            ("completions", "/v1/completions"),
            ("messages", "/v1/messages"),
            ("responses", "/v1/responses"),
        ] {
            let requests = Requests::default();
            requests.observe(
                &line(&format!(
                    "request aa taken: {kind}, model t27, streamed, max_tokens 8"
                )),
                100,
            );
            requests.observe(&line(&format!("POST {route}: {TOO_LONG}")), 100);
            let s = requests.summary(10, 100, 0);
            assert_eq!((s.waiting, s.recent.len()), (0, 1), "{kind}");
            let failed = &s.recent[0].request;
            assert_eq!((failed.id.as_str(), failed.model.as_str()), ("aa", "t27"));
            assert_eq!(failed.status, "failed");
            assert_eq!(
                failed.finish.as_deref(),
                Some("400 context_length_exceeded")
            );
            assert!(failed.error.as_deref().unwrap().contains("20053 tokens"));
        }
    }

    #[test]
    fn a_refusal_without_an_id_leaves_other_requests_alone() {
        let requests = Requests::default();
        let refuse = |text: &str, at| {
            requests.observe(&line(&format!("POST /v1/chat/completions: {text}")), at)
        };
        // One runs, one of another route waits, one has waited for longer.
        requests.observe(&line("request old taken: chat, model m"), 90);
        requests.observe(&line("request run taken: chat, model m"), 100);
        requests.observe(
            &line("request run started after 209 us: prompt of 67 tokens, 45 from the cache, 22 to compute"),
            100,
        );
        requests.observe(&line("request other taken: messages, model m"), 100);
        refuse(TOO_LONG, 100);
        let s = requests.summary(10, 100, 0);
        assert_eq!((s.waiting, s.running, s.recent.len()), (2, 1, 4));
        // A model that does not load is refused before a request is taken.
        requests.observe(&line("request new taken: chat, model m"), 101);
        refuse(
            "503 model_load_failed: the model 'x' could not be loaded: no room",
            101,
        );
        assert_eq!(requests.summary(10, 101, 0).waiting, 3);
        // A bad parameter, never taken, ends the one that waits by mistake;
        // it is put right when it starts.
        refuse(
            "400 invalid_request: temperature must be a finite number >= 0, got -5",
            101,
        );
        assert_eq!(requests.summary(10, 101, 0).waiting, 2);
        requests.observe(
            &line(
                "request new started after 3 s: prompt of 9 tokens, 0 from the cache, 9 to compute",
            ),
            104,
        );
        let running = requests.running(104, 0);
        let new = running.iter().find(|r| r.id == "new").unwrap();
        assert_eq!(
            (&new.finish, &new.error, new.finished_at),
            (&None, &None, None)
        );
    }

    #[test]
    fn a_counted_line_settles_its_count_call() {
        let requests = Arc::new(Requests::default());
        let counted = line(
            "request c1 counted: messages, model t27; the tokens of its prompt are counted and nothing is generated",
        );
        let taken = |id: &str| line(&format!("request {id} taken: chat, model t27"));
        // The next request taken is not mistaken for the count.
        drop(requests.count_call());
        requests.observe(&counted, 100);
        requests.observe(&taken("r1"), 100);
        let s = requests.summary(10, 100, 0);
        assert_eq!((s.waiting, s.recent.len()), (1, 1));
        // One taken before the "counted" line comes back with it.
        drop(requests.count_call());
        requests.observe(&taken("r2"), 101);
        assert_eq!(requests.summary(10, 101, 0).waiting, 1);
        requests.observe(&counted, 101);
        assert_eq!(requests.summary(10, 101, 0).waiting, 2);
        // Or is refused before that line.
        drop(requests.count_call());
        requests.observe(&taken("r3"), 102);
        requests.observe(
            &line(&format!("POST /v1/chat/completions: {TOO_LONG}")),
            102,
        );
        requests.observe(&counted, 102);
        let s = requests.summary(10, 102, 0);
        assert_eq!((s.waiting, s.recent.len()), (2, 3));
        assert_eq!(s.recent[0].request.id, "r3");
        assert_eq!(s.recent[0].request.status, "failed");
    }

    /// Four requests in the order Ares 1c90f89f logs them (2026-12-27), the
    /// timing lines after the last, with `from` replaced by `to`.
    fn read_reworded(from: &str, to: &str) -> (u64, Vec<&'static str>) {
        let requests = Requests::default();
        for id in ["a1", "a2", "a3", "a4"] {
            for what in [
                "taken: chat, model m",
                "started after 5.4 ms: prompt of 30 tokens, 10 from the cache, 20 to compute",
                "finished (stop): prompt of 30 tokens (10 from the cache), 40 generated (5 of them thinking)",
                "prompt eval time =    1715.93 ms /    20 tokens (    1.14 ms per token,   878.24 tokens per second)",
                "       eval time =      80.60 ms /    40 tokens (   11.51 ms per token,    86.85 tokens per second)",
            ] {
                let what = what.replace(from, to);
                requests.observe(&line(&format!("request {id} {what}")), 100);
                // The statistics may look between any two lines.
                assert!(requests.reading(100).2.is_empty());
            }
        }
        let (finished, _, missed) = requests.reading(100 + JUDGE_AFTER);
        (finished, missed)
    }

    #[test]
    fn a_reworded_line_is_noticed() {
        assert_eq!(read_reworded("", ""), (4, vec![]));
        for (from, to, missed) in [
            ("started after", "admitted after", "started after"),
            (
                "prompt of 30 tokens, ",
                "30 tokens to read, ",
                "started after",
            ),
            ("prompt eval time", "prompt read in", "prompt eval time"),
            ("       eval time", "decode time", "eval time"),
            ("40 generated", "40 written", "finished"),
        ] {
            assert_eq!(read_reworded(from, to), (4, vec![missed]), "{from}");
        }
        // With the first or the last line reworded no request is read to its
        // end; Ares' own count shows that (`logwatch`).
        assert_eq!(read_reworded("taken: ", "accepted: ").0, 0);
        assert_eq!(read_reworded("finished (", "done (").0, 0);
    }

    #[test]
    fn a_line_ares_leaves_out_for_a_reason_is_not_missed() {
        let requests = Requests::default();
        for id in ["a1", "a2", "a3", "a4"] {
            // Cancelled while it waited.
            requests.observe(&line(&format!("request {id} taken: chat, model m")), 100);
            requests.observe(
                &line(&format!("request {id} finished (cancelled): prompt of 30 tokens (0 from the cache), 0 generated")),
                100,
            );
        }
        for id in ["c1", "c2", "c3", "c4"] {
            // Cancelled while it wrote: no timing lines.
            for what in [
                "taken: chat, model m",
                "started after 1 ms: prompt of 30 tokens, 0 from the cache, 30 to compute",
                "finished (cancelled): prompt of 30 tokens (0 from the cache), 50 generated",
            ] {
                requests.observe(&line(&format!("request {id} {what}")), 100);
            }
        }
        for id in ["b1", "b2", "b3", "b4"] {
            // One token, from the step that read the prompt.
            for what in [
                "taken: chat, model m",
                "started after 1 ms: prompt of 30 tokens, 0 from the cache, 30 to compute",
                "prompt eval time = 3.0 ms / 30 tokens",
                "finished (length): prompt of 30 tokens (0 from the cache), 1 generated",
            ] {
                requests.observe(&line(&format!("request {id} {what}")), 100);
            }
        }
        assert_eq!(requests.reading(200), (12, 0, vec![]));
    }

    #[test]
    fn a_count_only_call_is_not_listed_as_waiting() {
        // Ares 8ec55ba's `/tokenize` with messages logs a "taken" line and
        // nothing more (2026-12-10).
        let requests = Arc::new(Requests::default());
        let taken = |id: &str| line(&format!("request {id} taken: chat, model x"));
        {
            let _call = requests.count_call();
            requests.observe(&taken("c1"), 100);
        }
        // Answered, its line read just after.
        let call = requests.count_call();
        drop(call);
        requests.observe(&taken("c2"), 100);
        let s = requests.summary(10, 100, 0);
        assert_eq!((s.waiting, s.recent.len()), (0, 0));

        // With no call open, a "taken" line is a request that waits.
        requests.observe(&taken("r1"), 101);
        assert_eq!(requests.summary(10, 101, 0).waiting, 1);

        // A call answered longer ago than the grace claims nothing.
        let call = requests.count_call();
        drop(call);
        for c in requests.counting.lock().unwrap().calls.iter_mut() {
            c.1 = Instant::now().checked_sub(COUNT_GRACE * 2);
        }
        requests.observe(&taken("r2"), 102);
        assert_eq!(requests.summary(10, 102, 0).waiting, 2);

        // A real request taken while a call was open is matched wrongly,
        // and comes back with its next line.
        {
            let _call = requests.count_call();
            requests.observe(&taken("r3"), 103);
        }
        assert_eq!(requests.summary(10, 103, 0).waiting, 2);
        requests.observe(
            &line("request r3 started after 2 s: prompt of 20 tokens, 0 from the cache, 20 to compute"),
            105,
        );
        let s = requests.summary(10, 105, 0);
        assert_eq!((s.waiting, s.running), (2, 1));
        assert_eq!(s.recent[0].request.id, "r3");
        assert!(
            requests
                .counting
                .lock()
                .unwrap()
                .counted
                .iter()
                .all(|r| r.id != "r3")
        );
    }
}
