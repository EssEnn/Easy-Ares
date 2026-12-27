//! Tells when Ares' log lines no longer read as Easy-Ares expects them.
//!
//! The recent requests (`src/requests.rs`) and the measured loads
//! (`src/memory.rs`) are read from the English text of Ares' log. A reworded
//! line gives no error, only a missing figure. What Ares reports elsewhere
//! shows that a line was due: its counter of finished requests (`/metrics`)
//! and a model's status (`/v1/models`). An idle Ares moves neither, so it
//! never causes a warning.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::stats::ModelStats;

/// Requests Ares must have finished with no line read for any of them.
const REQUESTS_UNREAD: u64 = 3;
/// How long a line may take after what Ares reports, in seconds.
const REQUEST_GRACE: u64 = 10;
const LOAD_GRACE: u64 = 30;
/// How long before Ares reports it a line may come, in seconds. Ares answers
/// `/metrics` only between steps, and a long prompt's step takes a minute; it
/// logs a load's figures before the model takes requests.
const REQUEST_AHEAD: u64 = 120;
const LOAD_AHEAD: u64 = 600;

/// What Easy-Ares read from Ares' log so far.
#[derive(Debug, Clone, Default)]
pub struct Read {
    /// Lines read that end a request.
    pub finished: u64,
    /// Refusals read. Whether Ares counts a refused request as finished is
    /// not known, so one only accounts for a request, it proves nothing.
    pub refused: u64,
    /// Lines whose figures were missing in the latest requests.
    pub request_lines: Vec<&'static str>,
    /// Loads whose figures were read.
    pub loads: u64,
    /// Lines whose figures were missing in the latest of them.
    pub load_lines: Vec<&'static str>,
}

/// Matches what Ares reports with the lines read for it, in either order.
#[derive(Debug, Default)]
struct Tally {
    /// Reported with no line yet, and since when.
    unread: u64,
    since: u64,
    /// Lines read ahead of the report: when, and how many.
    ahead: VecDeque<(u64, u64)>,
}

impl Tally {
    fn read(&mut self, now: u64, lines: u64, keep: u64) {
        self.ahead.retain(|(at, _)| now.saturating_sub(*at) <= keep);
        let matched = lines.min(self.unread);
        self.unread -= matched;
        if lines > matched {
            self.ahead.push_back((now, lines - matched));
        }
    }

    fn reported(&mut self, now: u64, mut count: u64) {
        while count > 0
            && let Some((_, lines)) = self.ahead.front_mut()
        {
            let matched = count.min(*lines);
            count -= matched;
            *lines -= matched;
            if *lines == 0 {
                self.ahead.pop_front();
            }
        }
        if count > 0 {
            if self.unread == 0 {
                self.since = now;
            }
            self.unread += count;
        }
    }

    fn overdue(&self, now: u64, least: u64, grace: u64) -> bool {
        self.unread >= least && now.saturating_sub(self.since) >= grace
    }
}

/// Compares, at every tick of the statistics, what the supervised Ares
/// reports with what was read from its log.
#[derive(Debug, Default)]
pub struct LogWatch {
    pid: Option<u32>,
    read: Read,
    requests: Tally,
    loads: Tally,
    load_lines: Vec<&'static str>,
    /// Each loaded model's finished requests, where its metrics answered.
    finished: HashMap<String, u64>,
    loaded: HashSet<String>,
}

impl LogWatch {
    /// `models` is `None` when Ares did not answer.
    pub fn observe(
        &mut self,
        now: u64,
        pid: Option<u32>,
        models: Option<&[ModelStats]>,
        read: Read,
    ) -> Vec<String> {
        if self.pid != pid {
            *self = Self {
                pid,
                read: std::mem::take(&mut self.read),
                ..Self::default()
            };
        }
        let finished = read.finished.saturating_sub(self.read.finished);
        let refused = read.refused.saturating_sub(self.read.refused);
        let loads = read.loads.saturating_sub(self.read.loads);
        self.requests.read(now, finished + refused, REQUEST_AHEAD);
        self.loads.read(now, loads, LOAD_AHEAD);
        // One line read proves the wording: what is still unmatched was
        // missed for another reason.
        if finished > 0 {
            self.requests.unread = 0;
        }
        if loads > 0 {
            self.loads.unread = 0;
            self.load_lines.clone_from(&read.load_lines);
        }
        self.read = read;
        if pid.is_none() {
            return Vec::new();
        }
        if let Some(models) = models {
            self.reported(now, models);
        }
        self.warnings(now)
    }

    fn reported(&mut self, now: u64, models: &[ModelStats]) {
        let mut finished = 0;
        for model in models.iter().filter(|m| m.loaded && m.error.is_none()) {
            let total = model.requests_finished_total;
            // The first figure is where counting starts; a lower one means
            // Ares began again at a load.
            finished += match self.finished.insert(model.id.clone(), total) {
                Some(before) if total >= before => total - before,
                Some(_) => total,
                None => 0,
            };
        }
        self.requests.reported(now, finished);
        let loaded: HashSet<String> = models
            .iter()
            .filter(|m| m.loaded)
            .map(|m| m.id.clone())
            .collect();
        let new = loaded.difference(&self.loaded).count() as u64;
        self.loads.reported(now, new);
        self.loaded = loaded;
    }

    fn warnings(&self, now: u64) -> Vec<String> {
        const CAUSE: &str = "This Ares build may word its log differently than Easy-Ares expects; look for an Easy-Ares update.";
        let quoted = |lines: &[&str]| {
            let lines: Vec<String> = lines.iter().map(|l| format!("\"{l} …\"")).collect();
            lines.join(", ")
        };
        let mut warnings = Vec::new();
        if self.requests.overdue(now, REQUESTS_UNREAD, REQUEST_GRACE) {
            warnings.push(format!(
                "Ares finishes requests, but Easy-Ares cannot read them from Ares' log: Recent requests is incomplete. {CAUSE}"
            ));
        } else if !self.read.request_lines.is_empty() {
            warnings.push(format!(
                "Recent requests lacks figures: Easy-Ares cannot read these lines of Ares' log: {}. {CAUSE}",
                quoted(&self.read.request_lines)
            ));
        }
        if self.loads.overdue(now, 1, LOAD_GRACE) {
            warnings.push(format!(
                "Ares loaded a model, but Easy-Ares cannot read the memory it took from Ares' log: memory estimates do not use this load. {CAUSE}"
            ));
        } else if !self.load_lines.is_empty() {
            warnings.push(format!(
                "The memory measured at the last model load lacks figures: Easy-Ares cannot read these lines of Ares' log: {}. {CAUSE}",
                quoted(&self.load_lines)
            ));
        }
        warnings
    }
}

/// Whether Ares logs the lines these figures come from under a `RUST_LOG`
/// filter: they are of level info. A filter that quiets any part of Ares, or
/// everything it does not name, counts as not logging them.
pub fn logs_info(filter: &str) -> bool {
    let quiet = |level: &str| {
        matches!(
            level.trim().to_ascii_lowercase().as_str(),
            "off" | "error" | "warn" | "0" | "1" | "2"
        )
    };
    let mut named = false;
    let mut general = None;
    for part in filter.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('=') {
            Some((target, level)) if target.trim_start().starts_with("ares") => {
                if quiet(level) {
                    return false;
                }
                named = true;
            }
            Some(_) => {}
            None => general = Some(!quiet(part)),
        }
    }
    general.unwrap_or(named || filter.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(finished: u64) -> Vec<ModelStats> {
        vec![ModelStats {
            id: "m".into(),
            loaded: true,
            requests_finished_total: finished,
            ..ModelStats::default()
        }]
    }

    fn read(finished: u64, loads: u64) -> Read {
        Read {
            finished,
            loads,
            ..Read::default()
        }
    }

    /// A watch on an Ares whose load was read, with 42 requests finished.
    fn watching() -> LogWatch {
        let mut watch = LogWatch::default();
        assert!(watch.observe(0, Some(1), None, read(0, 1)).is_empty());
        assert!(
            watch
                .observe(100, Some(1), Some(&model(42)), read(0, 1))
                .is_empty()
        );
        watch
    }

    #[test]
    fn an_idle_ares_causes_no_warning() {
        let mut watch = watching();
        for now in [200, 4_000, 400_000] {
            assert!(
                watch
                    .observe(now, Some(1), Some(&model(42)), read(0, 1))
                    .is_empty()
            );
        }
        // Nor does one that is stopped, or does not answer.
        assert!(watch.observe(400_100, Some(1), None, read(0, 1)).is_empty());
        assert!(watch.observe(400_200, None, None, read(0, 1)).is_empty());
    }

    #[test]
    fn requests_ares_counts_but_that_cannot_be_read_are_warned_of() {
        let mut watch = watching();
        let mut at =
            |now, total, lines| watch.observe(now, Some(1), Some(&model(total)), read(lines, 1));
        // Two are too few to tell, and the lines of three may be on the way.
        assert!(at(101, 44, 0).is_empty());
        assert!(at(150, 44, 0).is_empty());
        assert!(at(151, 45, 0)[0].contains("Recent requests is incomplete"));
        // A line that reads takes the warning back.
        assert!(at(160, 46, 1).is_empty());
        assert!(at(161, 50, 1).is_empty());
        assert_eq!(at(171, 50, 1).len(), 1);
    }

    #[test]
    fn lines_read_before_ares_counts_their_requests_are_matched() {
        let mut watch = watching();
        let mut at =
            |now, total, lines| watch.observe(now, Some(1), Some(&model(total)), read(lines, 1));
        // Ares answers its metrics late: five lines, then five requests.
        assert!(at(101, 42, 5).is_empty());
        assert!(at(160, 47, 5).is_empty());
        assert!(at(300, 47, 5).is_empty());
    }

    #[test]
    fn refused_requests_are_accounted_for() {
        let mut watch = watching();
        let refused = Read {
            refused: 4,
            ..read(0, 1)
        };
        watch.observe(101, Some(1), Some(&model(46)), refused.clone());
        assert!(
            watch
                .observe(200, Some(1), Some(&model(46)), refused)
                .is_empty()
        );
    }

    #[test]
    fn a_load_that_cannot_be_read_is_warned_of() {
        let mut watch = LogWatch::default();
        let unloaded = [ModelStats {
            id: "m".into(),
            ..ModelStats::default()
        }];
        assert!(
            watch
                .observe(0, Some(1), Some(&unloaded), read(0, 0))
                .is_empty()
        );
        assert!(
            watch
                .observe(500, Some(1), Some(&model(0)), read(0, 0))
                .is_empty()
        );
        let warnings = watch.observe(530, Some(1), Some(&model(0)), read(0, 0));
        assert!(warnings[0].contains("Ares loaded a model"), "{warnings:?}");
        // The next Ares starts anew, and its load is read.
        assert!(watch.observe(531, None, None, read(0, 0)).is_empty());
        assert!(watch.observe(532, Some(2), None, read(0, 1)).is_empty());
        for now in [540, 900] {
            assert!(
                watch
                    .observe(now, Some(2), Some(&model(0)), read(0, 1))
                    .is_empty()
            );
        }
    }

    #[test]
    fn single_lines_that_cannot_be_read_are_named() {
        let mut watch = watching();
        let partial = Read {
            finished: 3,
            request_lines: vec!["started after"],
            loads: 2,
            load_lines: vec!["plan: K in"],
            ..Read::default()
        };
        let warnings = watch.observe(101, Some(1), Some(&model(45)), partial);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("\"started after …\""));
        assert!(warnings[1].contains("\"plan: K in …\""));
    }

    #[test]
    fn a_quiet_log_filter_is_recognized() {
        for filter in [
            "",
            "info",
            "debug",
            "info,ares=debug",
            "warn,hyper=off,info",
        ] {
            assert!(logs_info(filter), "{filter}");
        }
        assert!(logs_info("ares=info"));
        for filter in [
            "warn",
            "ERROR",
            "off",
            "info,ares_server=warn",
            "hyper=info",
        ] {
            assert!(!logs_info(filter), "{filter}");
        }
    }
}
