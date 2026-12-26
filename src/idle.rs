//! Unloads a model that has gone its configuration's `idle-unload` without a
//! request.
//!
//! Ares has its own idle unload, but it counts every call that names a
//! loaded model as a use, including `GET /metrics?model=`, which the
//! statistics sampler makes every second; so Ares never sees the model idle.
//! Easy-Ares therefore watches each loaded model's request counters and
//! running requests itself and asks Ares to unload it when they stand still
//! for long enough.

use std::collections::HashMap;

use crate::stats::ModelStats;
use crate::store::Config;

/// Seconds before asking Ares again to unload a model it has not unloaded.
const ASK_AGAIN_SECS: u64 = 60;

#[derive(Debug, Default)]
pub struct IdleWatch {
    seen: HashMap<String, Seen>,
}

#[derive(Debug)]
struct Seen {
    last_used: u64,
    counters: (u64, u64, u64),
    asked_at: Option<u64>,
}

impl IdleWatch {
    /// Notes what each model did since the last sample and returns the ids
    /// of the loaded models to unload, with the seconds each has been idle.
    /// `limits` holds the idle time of each configuration that has one.
    pub fn observe(
        &mut self,
        now: u64,
        models: &[ModelStats],
        limits: &HashMap<String, u64>,
    ) -> Vec<(String, u64)> {
        self.seen
            .retain(|id, _| models.iter().any(|m| m.loaded && &m.id == id));
        let mut due = Vec::new();
        for model in models.iter().filter(|m| m.loaded) {
            let counters = (
                model.prompt_tokens_total,
                model.generated_tokens_total,
                model.requests_finished_total,
            );
            let seen = self.seen.entry(model.id.clone()).or_insert(Seen {
                last_used: now,
                counters,
                asked_at: None,
            });
            if model.sequences > 0 || seen.counters != counters {
                seen.last_used = now;
                seen.counters = counters;
                seen.asked_at = None;
                continue;
            }
            let Some(limit) = limits.get(&model.id) else {
                continue;
            };
            let idle = now.saturating_sub(seen.last_used);
            let asked_lately = seen
                .asked_at
                .is_some_and(|at| now.saturating_sub(at) < ASK_AGAIN_SECS);
            if idle >= *limit && !asked_lately {
                seen.asked_at = Some(now);
                due.push((model.id.clone(), idle));
            }
        }
        due
    }
}

/// The idle time of each configuration that unloads when idle, in seconds.
pub fn limits(configs: &[Config]) -> HashMap<String, u64> {
    configs
        .iter()
        .filter_map(|c| idle_seconds(&c.idle_unload).map(|s| (c.id.clone(), s)))
        .collect()
}

/// `idle-unload` in seconds: seconds, or a number with s, m or h. `None`
/// for never (or empty, or a value that is not one of these).
pub fn idle_seconds(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() || value == "never" {
        return None;
    }
    let (number, unit) = match value.char_indices().last() {
        Some((at, c)) if c.is_ascii_alphabetic() => (&value[..at], c),
        _ => (value, 's'),
    };
    let scale = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return None,
    };
    number.parse::<u64>().ok()?.checked_mul(scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, loaded: bool, finished: u64, sequences: u64) -> ModelStats {
        ModelStats {
            id: id.into(),
            loaded,
            requests_finished_total: finished,
            sequences,
            ..ModelStats::default()
        }
    }

    #[test]
    fn idle_values_parse() {
        assert_eq!(idle_seconds("10m"), Some(600));
        assert_eq!(idle_seconds("90s"), Some(90));
        assert_eq!(idle_seconds("600"), Some(600));
        assert_eq!(idle_seconds("2h"), Some(7200));
        assert_eq!(idle_seconds("never"), None);
        assert_eq!(idle_seconds(""), None);
        assert_eq!(idle_seconds("5d"), None);
    }

    #[test]
    fn a_model_is_unloaded_after_its_idle_time_and_not_while_used() {
        let limits: HashMap<String, u64> = [("a".to_string(), 600)].into_iter().collect();
        let mut watch = IdleWatch::default();
        // First seen loaded at 0: that counts as its last use.
        assert!(
            watch
                .observe(0, &[model("a", true, 0, 0)], &limits)
                .is_empty()
        );
        // A request runs, then finishes: both count as use.
        assert!(
            watch
                .observe(300, &[model("a", true, 0, 1)], &limits)
                .is_empty()
        );
        assert!(
            watch
                .observe(500, &[model("a", true, 1, 0)], &limits)
                .is_empty()
        );
        assert!(
            watch
                .observe(1099, &[model("a", true, 1, 0)], &limits)
                .is_empty()
        );
        assert_eq!(
            watch.observe(1100, &[model("a", true, 1, 0)], &limits),
            [("a".to_string(), 600)]
        );
        // Not asked again at once if Ares has not unloaded it yet.
        assert!(
            watch
                .observe(1101, &[model("a", true, 1, 0)], &limits)
                .is_empty()
        );
        assert_eq!(
            watch
                .observe(1160, &[model("a", true, 1, 0)], &limits)
                .len(),
            1
        );
        // Once unloaded and loaded again, the clock starts again.
        assert!(
            watch
                .observe(1200, &[model("a", false, 0, 0)], &limits)
                .is_empty()
        );
        assert!(
            watch
                .observe(1300, &[model("a", true, 0, 0)], &limits)
                .is_empty()
        );
        assert!(
            watch
                .observe(1899, &[model("a", true, 0, 0)], &limits)
                .is_empty()
        );
        assert_eq!(
            watch
                .observe(1900, &[model("a", true, 0, 0)], &limits)
                .len(),
            1
        );
    }

    #[test]
    fn a_model_without_a_limit_stays_loaded() {
        let mut watch = IdleWatch::default();
        let none = HashMap::new();
        assert!(
            watch
                .observe(0, &[model("b", true, 0, 0)], &none)
                .is_empty()
        );
        assert!(
            watch
                .observe(100_000, &[model("b", true, 0, 0)], &none)
                .is_empty()
        );
    }
}
