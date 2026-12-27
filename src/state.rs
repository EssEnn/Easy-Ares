use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;

use crate::events::EventBus;
use crate::stats::Stats;
use crate::store::Store;
use crate::supervisor::Supervisor;
use crate::util::{now_secs, operation_id};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub supervisor: Supervisor,
    pub stats: Stats,
    pub events: EventBus,
    /// What Ares measured when it loaded each model file.
    pub memory: Arc<crate::memory::Profiles>,
    /// Revisions, trash and earlier applies, for undo.
    pub history: Arc<crate::history::History>,
    pub builds: Arc<crate::builds::Builds>,
    /// Ares releases: the check and the download.
    pub releases: Arc<crate::releases::Releases>,
    /// Easy-Ares' own updates.
    pub updates: Arc<crate::update::Updater>,
    /// Whether a test run holds Ares.
    pub maintenance: Arc<crate::bench::Maintenance>,
    pub tests: Arc<crate::testbench::TestBench>,
    /// The one-button setup under way.
    pub setup: Arc<crate::setup::Current>,
    pub operations: Arc<RwLock<HashMap<String, Operation>>>,
    pub started_at: u64,
    pub active_requests: Arc<AtomicU64>,
    pub proxy_errors: Arc<AtomicU64>,
    shutdown_tx: watch::Sender<bool>,
}

impl AppState {
    pub fn active_requests(&self) -> u64 {
        self.active_requests.load(Ordering::Relaxed)
    }

    pub fn proxy_error(&self) {
        self.proxy_errors.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub message: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    pub config_id: Option<String>,
}

/// Ended operations kept for clients that still ask about them.
const OPERATIONS_KEPT: usize = 200;

fn forget_old(operations: &mut HashMap<String, Operation>) {
    let mut ended: Vec<(u64, String)> = operations
        .values()
        .filter_map(|o| Some((o.ended_at?, o.id.clone())))
        .collect();
    ended.sort();
    for (_, id) in ended.iter().rev().skip(OPERATIONS_KEPT) {
        operations.remove(id);
    }
}

impl AppState {
    pub fn new(store: Arc<Store>) -> Self {
        let events = EventBus::new(4096);
        let builds = Arc::new(crate::builds::Builds::open(store.paths.builds_dir.clone()));
        let supervisor = Supervisor::new(store.clone(), builds.clone(), events.clone());
        let memory = Arc::new(crate::memory::Profiles::open(
            store.paths.state_dir.join("memory-profiles.json"),
        ));
        crate::memory::spawn_recorder(memory.clone(), supervisor.subscribe_logs());
        let stats = Stats::spawn(
            store.clone(),
            supervisor.clone(),
            events.clone(),
            memory.clone(),
        );
        let history = Arc::new(crate::history::History::open(&store.paths.state_dir));
        let releases = Arc::new(crate::releases::Releases::open(
            store.paths.releases_dir.clone(),
            &store.paths.state_dir,
            events.clone(),
        ));
        let updates = Arc::new(crate::update::Updater::open(
            store.paths.releases_dir.with_file_name("update"),
            &store.paths.state_dir,
            events.clone(),
            crate::update::Installation::detect(),
        ));
        let maintenance = Arc::new(crate::bench::Maintenance::default());
        supervisor.respect_claims(maintenance.claim_flag());
        let tests = Arc::new(crate::testbench::TestBench::open(&store.paths.state_dir));
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            store,
            supervisor,
            stats,
            events,
            memory,
            history,
            builds,
            releases,
            updates,
            maintenance,
            tests,
            setup: Arc::default(),
            operations: Arc::new(RwLock::new(HashMap::new())),
            started_at: now_secs(),
            active_requests: Arc::new(AtomicU64::new(0)),
            proxy_errors: Arc::new(AtomicU64::new(0)),
            shutdown_tx,
        }
    }

    pub fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn shutdown(&self) {
        // Kept also when nobody listens yet: `send` would drop it.
        self.shutdown_tx.send_replace(true);
    }

    pub fn start_operation(&self, kind: &str, config_id: Option<String>) -> String {
        let id = operation_id();
        let operation = Operation {
            id: id.clone(),
            kind: kind.into(),
            status: "running".into(),
            message: "started".into(),
            started_at: now_secs(),
            ended_at: None,
            error: None,
            config_id,
        };
        {
            let mut operations = self.operations.write().unwrap();
            operations.insert(id.clone(), operation.clone());
            forget_old(&mut operations);
        }
        self.events.send(
            "operation",
            serde_json::to_value(&operation).unwrap_or_default(),
        );
        id
    }

    pub fn update_operation(&self, id: &str, status: &str, message: &str, error: Option<String>) {
        let operation = {
            let mut operations = self.operations.write().unwrap();
            let Some(operation) = operations.get_mut(id) else {
                return;
            };
            operation.status = status.into();
            operation.message = message.into();
            operation.error = error;
            if status != "running" {
                operation.ended_at = Some(now_secs());
            }
            operation.clone()
        };
        self.events.send(
            "operation",
            serde_json::to_value(&operation).unwrap_or_default(),
        );
    }

    pub fn operation(&self, id: &str) -> Option<Operation> {
        self.operations.read().unwrap().get(id).cloned()
    }

    pub fn operations(&self) -> Vec<Operation> {
        let mut all: Vec<_> = self.operations.read().unwrap().values().cloned().collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.started_at));
        all
    }

    pub fn emit(&self, kind: &str, data: Value) {
        self.events.send(kind, data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_operations_are_forgotten_but_never_one_under_way() {
        let mut operations: HashMap<String, Operation> = (0..OPERATIONS_KEPT as u64 + 10)
            .map(|n| {
                let operation = Operation {
                    id: format!("op-{n}"),
                    kind: "apply".into(),
                    status: if n == 0 { "running" } else { "done" }.into(),
                    message: String::new(),
                    started_at: n,
                    ended_at: (n > 0).then_some(n),
                    error: None,
                    config_id: None,
                };
                (operation.id.clone(), operation)
            })
            .collect();
        forget_old(&mut operations);
        assert_eq!(operations.len(), OPERATIONS_KEPT + 1);
        assert!(operations.contains_key("op-0"));
        assert!(!operations.contains_key("op-1"));
    }
}
